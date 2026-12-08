pub mod accounts;
pub mod blocking;
pub mod registry;
pub mod snapshot;

use snapshot::ProviderResult;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct FetchOptions {
    pub timeout: Arc<Duration>,
    pub allow_browser_cookies: bool,
    pub allow_custom_endpoints: bool,
    pub refresh_ambient_tokens: bool,
}

impl FetchOptions {
    pub fn new(
        timeout_secs: u64,
        allow_browser_cookies: bool,
        allow_custom_endpoints: bool,
    ) -> Self {
        Self {
            timeout: Arc::new(Duration::from_secs(timeout_secs)),
            allow_browser_cookies,
            allow_custom_endpoints,
            refresh_ambient_tokens: false,
        }
    }

    pub fn with_refresh_ambient_tokens(mut self, enabled: bool) -> Self {
        self.refresh_ambient_tokens = enabled;
        self
    }
}

pub async fn fetch_all(
    providers: &[snapshot::ProviderId],
    options: &FetchOptions,
) -> Vec<ProviderResult> {
    let handles: Vec<_> = providers
        .iter()
        .copied()
        .map(|provider| {
            let options = options.clone();
            tokio::spawn(async move { registry::fetch_provider(provider, &options).await })
        })
        .collect();

    let mut results = Vec::new();
    for (provider, handle) in providers.iter().copied().zip(handles) {
        match handle.await {
            // One provider kind can yield several account results.
            Ok(mut provider_results) => results.append(&mut provider_results),
            Err(error) => {
                eprintln!("Error fetching provider: {error}");
                results.push(ProviderResult::unavailable(
                    provider,
                    "internal error (task failed)",
                ));
            }
        }
    }
    results.sort_by_key(|result| result.name.clone());
    results
}
