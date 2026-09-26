use super::FetchOptions;
use super::accounts::{self, AccountContext};
use super::snapshot::{ProviderId, ProviderResult, WindowType};
use crate::providers;

#[derive(Debug, Clone, Copy)]
pub struct ProviderDescriptor {
    pub id: ProviderId,
    pub display_name: &'static str,
    pub aliases: &'static [&'static str],
    pub default_enabled: bool,
    pub auth_methods: &'static [&'static str],
    pub windows: &'static [WindowType],
}

pub const PROVIDERS: &[ProviderDescriptor] = &[
    ProviderDescriptor {
        id: ProviderId::Codex,
        display_name: "Codex",
        aliases: &["codex", "chatgpt"],
        default_enabled: true,
        auth_methods: &["~/.codex/auth.json"],
        windows: &[WindowType::FiveHours, WindowType::Weekly],
    },
    ProviderDescriptor {
        id: ProviderId::Claude,
        display_name: "Claude",
        aliases: &["claude", "anthropic"],
        default_enabled: false,
        auth_methods: &["~/.claude/.credentials.json"],
        windows: &[WindowType::FiveHours, WindowType::Weekly],
    },
    ProviderDescriptor {
        id: ProviderId::Zai,
        display_name: "Z.ai",
        aliases: &["zai", "z.ai", "zhipu"],
        default_enabled: true,
        auth_methods: &[
            "ZAI_API_KEY",
            "ZHIPU_API_KEY",
            "~/.api-zai",
            "opencode auth.json",
        ],
        windows: &[
            WindowType::FiveHours,
            WindowType::Weekly,
            WindowType::Monthly,
        ],
    },
    ProviderDescriptor {
        id: ProviderId::Ollama,
        display_name: "Ollama Cloud",
        aliases: &["ollama", "ollama-cloud"],
        default_enabled: true,
        auth_methods: &[
            "OLLAMA_SESSION_COOKIE",
            "~/.config/ollama-usage/session",
            "Firefox cookies (with --browser-cookies)",
        ],
        windows: &[WindowType::FiveHours, WindowType::Weekly],
    },
    ProviderDescriptor {
        id: ProviderId::OpenCode,
        display_name: "OpenCode Go",
        aliases: &["opencode-go", "opencode", "go"],
        default_enabled: true,
        auth_methods: &[
            "OpenCode Go Usage API",
            "OPENCODE_GO_API_KEY",
            "~/.local/share/opencode/auth.json (opencode-go)",
            "OPENCODE_GO_WORKSPACE_ID",
            "OPENCODE_GO_AUTH_COOKIE",
            "~/.config/opencode-quota/opencode-go.json",
            "Firefox/Chrome cookies (with --browser-cookies)",
        ],
        windows: &[
            WindowType::FiveHours,
            WindowType::Weekly,
            WindowType::Monthly,
        ],
    },
    ProviderDescriptor {
        id: ProviderId::MiniMax,
        display_name: "MiniMax",
        aliases: &["minimax"],
        default_enabled: false,
        auth_methods: &[
            "MINIMAX_API_KEY",
            "MINIMAX_SUBSCRIPTION_KEY",
            "~/.api-minimax",
            "Firefox cookies (with --browser-cookies)",
        ],
        windows: &[WindowType::FiveHours, WindowType::Weekly],
    },
    ProviderDescriptor {
        id: ProviderId::Antigravity,
        display_name: "Antigravity",
        aliases: &["antigravity", "agy", "gemini"],
        default_enabled: true,
        auth_methods: &[
            "Antigravity Language Server",
            "~/.gemini/antigravity-cli",
            "~/.gemini/oauth_creds.json",
        ],
        windows: &[WindowType::FiveHours, WindowType::Weekly],
    },
    ProviderDescriptor {
        id: ProviderId::Devin,
        display_name: "Devin",
        aliases: &["devin", "devin-cli", "cognition"],
        default_enabled: true,
        auth_methods: &[
            "~/.local/share/devin/credentials.toml",
            "~/.config/devin/config.json",
            "DEVIN_API_TOKEN",
        ],
        windows: &[WindowType::Daily, WindowType::Weekly],
    },
];

/// Default-enabled providers plus any provider with accounts in the config.
pub fn default_provider_ids() -> Vec<ProviderId> {
    let configured = accounts::configured_provider_ids();
    PROVIDERS
        .iter()
        .filter(|provider| provider.default_enabled || configured.contains(&provider.id))
        .map(|provider| provider.id)
        .collect()
}

pub fn all_provider_ids() -> Vec<ProviderId> {
    PROVIDERS.iter().map(|provider| provider.id).collect()
}

pub fn provider_ids_from_specs(specs: &[String]) -> Vec<ProviderId> {
    if specs.is_empty() {
        return default_provider_ids();
    }

    let mut seen = std::collections::HashSet::new();
    specs
        .iter()
        .filter_map(|spec| find_by_alias(spec).map(|provider| provider.id))
        .filter(|provider| seen.insert(*provider))
        .collect()
}

pub fn provider_list_help() -> String {
    PROVIDERS
        .iter()
        .map(|provider| provider.aliases[0])
        .collect::<Vec<_>>()
        .join(",")
}

pub fn find_by_alias(alias: &str) -> Option<&'static ProviderDescriptor> {
    let normalized = alias.trim().to_ascii_lowercase();
    PROVIDERS.iter().find(|provider| {
        provider
            .aliases
            .iter()
            .any(|candidate| *candidate == normalized)
    })
}

/// Fetches every configured account of one provider kind. Without a config
/// file this is exactly one implicit account, matching the original behavior.
pub async fn fetch_provider(id: ProviderId, options: &FetchOptions) -> Vec<ProviderResult> {
    let handles: Vec<_> = accounts::for_provider(id)
        .into_iter()
        .map(|account| {
            let options = options.clone();
            let name = account.name.clone();
            (
                name,
                tokio::spawn(async move { dispatch_provider(id, &options, &account).await }),
            )
        })
        .collect();

    let mut results = Vec::with_capacity(handles.len());
    for (name, handle) in handles {
        let result = match handle.await {
            Ok(result) => result,
            Err(_) => ProviderResult::unavailable(id, "internal error (task failed)"),
        };
        results.push((name, result));
    }
    label_account_results(id, results)
}

/// Assigns names and keys, and merges sources that resolve to one account.
///
/// The unnamed default login (e.g. `~/.claude`) often is one of the named
/// accounts; when identities match, the named entry wins so that the account
/// shows up once under the name the user chose.
fn label_account_results(
    id: ProviderId,
    results: Vec<(Option<String>, ProviderResult)>,
) -> Vec<ProviderResult> {
    let mut kept: Vec<(Option<String>, ProviderResult)> = Vec::with_capacity(results.len());
    for (name, result) in results {
        let duplicate = result.identity.as_ref().and_then(|identity| {
            kept.iter()
                .position(|(_, other)| other.identity.as_ref().is_some_and(|o| o.id == identity.id))
        });
        match duplicate {
            Some(index) if kept[index].0.is_none() && name.is_some() => {
                kept[index] = (name, result)
            }
            Some(_) => {}
            None => kept.push((name, result)),
        }
    }

    // An unidentified default login that is not signed in is noise next to
    // named accounts (e.g. `~/.claude` after moving every account to its own
    // login); on its own it still reports how to sign in.
    if kept.iter().any(|(name, _)| name.is_some()) {
        kept.retain(|(name, result)| {
            name.is_some()
                || result.identity.is_some()
                || result.status == crate::engine::snapshot::ProviderStatus::Available
        });
    }

    let several = kept.len() > 1;
    kept.into_iter()
        .map(|(name, mut result)| {
            let label = name.clone().or_else(|| {
                // Tell the default login apart from named accounts by email.
                several
                    .then(|| {
                        result
                            .identity
                            .as_ref()
                            .and_then(|identity| identity.email.clone())
                    })
                    .flatten()
            });
            result.name = match &label {
                Some(label) => format!("{} ({})", id.display_name(), label),
                None => id.display_name().to_string(),
            };
            result.key = Some(match &name {
                Some(name) => format!("{}:{}", id.as_str(), name),
                None => id.as_str().to_string(),
            });
            result.account = label;
            result
        })
        .collect()
}

async fn dispatch_provider(
    id: ProviderId,
    options: &FetchOptions,
    account: &AccountContext,
) -> ProviderResult {
    match id {
        ProviderId::Zai => providers::zai::fetch(options, account).await,
        ProviderId::Codex => providers::codex::fetch(options, account).await,
        ProviderId::Claude => providers::claude::fetch(options, account).await,
        ProviderId::OpenCode => providers::opencode::fetch(options, account).await,
        ProviderId::Ollama => providers::ollama::fetch(options, account).await,
        ProviderId::MiniMax => providers::minimax::fetch(options, account).await,
        ProviderId::Antigravity => providers::antigravity::fetch(options, account).await,
        ProviderId::Devin => providers::devin::fetch(options, account).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_provider_specs_are_detectable() {
        assert!(find_by_alias("codex").is_some());
        assert_eq!(
            find_by_alias("anthropic").map(|provider| provider.id),
            Some(ProviderId::Claude)
        );
        assert!(find_by_alias("definitely-not-a-provider").is_none());
    }

    #[test]
    fn aliases_do_not_duplicate_provider_fetches() {
        let specs = vec!["codex".to_string(), "chatgpt".to_string()];
        assert_eq!(provider_ids_from_specs(&specs), vec![ProviderId::Codex]);
    }

    fn identified(id: &str) -> ProviderResult {
        let mut result = ProviderResult::unavailable(ProviderId::Claude, "x");
        result.identity = Some(crate::engine::snapshot::AccountIdentity {
            id: id.to_string(),
            email: Some(format!("{id}@example.com")),
            organization: None,
        });
        result
    }

    #[test]
    fn default_login_matching_a_named_account_is_shown_once() {
        let results = label_account_results(
            ProviderId::Claude,
            vec![
                (None, identified("a")),
                (Some("team".into()), identified("b")),
                (Some("personal".into()), identified("a")),
            ],
        );
        let keys: Vec<_> = results.iter().map(|r| r.key.clone().unwrap()).collect();
        assert_eq!(keys, vec!["claude:personal", "claude:team"]);
        assert_eq!(results[0].name, "Claude (personal)");
    }

    #[test]
    fn unmatched_default_login_is_labeled_by_email_among_several() {
        let results = label_account_results(
            ProviderId::Claude,
            vec![
                (None, identified("a")),
                (Some("team".into()), identified("b")),
            ],
        );
        assert_eq!(results[0].key.as_deref(), Some("claude"));
        assert_eq!(results[0].account.as_deref(), Some("a@example.com"));
        assert_eq!(results[0].name, "Claude (a@example.com)");
    }

    #[test]
    fn signed_out_default_login_is_hidden_next_to_named_accounts() {
        let signed_out = ProviderResult::auth_required(ProviderId::Claude);
        let results = label_account_results(
            ProviderId::Claude,
            vec![
                (None, signed_out.clone()),
                (Some("team".into()), identified("b")),
            ],
        );
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].key.as_deref(), Some("claude:team"));

        let alone = label_account_results(ProviderId::Claude, vec![(None, signed_out)]);
        assert_eq!(alone.len(), 1);
    }

    #[test]
    fn single_default_login_keeps_the_plain_name() {
        let results = label_account_results(ProviderId::Claude, vec![(None, identified("a"))]);
        assert_eq!(results[0].name, "Claude");
        assert_eq!(results[0].account, None);
    }

    #[test]
    fn opencode_go_is_included_in_the_default_provider_set() {
        assert!(default_provider_ids().contains(&ProviderId::OpenCode));
    }
}
