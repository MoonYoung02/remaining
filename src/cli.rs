use crate::engine::FetchOptions;
use crate::engine::registry;
use crate::engine::snapshot::{ProviderResult, WindowType};
use crate::output;
use clap::{Parser, Subcommand};
use std::num::NonZeroU64;
use std::time::Duration;

#[derive(Parser)]
#[command(name = "remaining")]
#[command(version)]
#[command(about = "A small CLI and GNOME panel indicator for AI usage quotas.")]
#[command(
    after_help = "Exit codes:\n  0  at least one provider is available\n  1  no provider is available\n  2  usage error (unknown provider, invalid flags)\n  130  interrupted with Ctrl+C\n  143  stopped with SIGTERM"
)]
pub struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    #[arg(long, help = "Output in JSON format")]
    json: bool,

    #[arg(long, requires = "json", help = "Pretty-print JSON output")]
    pretty: bool,

    #[arg(
        long,
        value_delimiter = ',',
        help = "Only check specific providers. Example: --provider codex,zai,ollama"
    )]
    provider: Vec<String>,

    #[arg(
        long,
        conflicts_with = "provider",
        help = "Check every supported provider"
    )]
    all: bool,

    #[arg(
        long,
        conflicts_with = "no_browser_cookies",
        help = "Allow reading cookies from local browser profiles (disabled by default)"
    )]
    browser_cookies: bool,

    // Retained for compatibility with existing scripts; cookies are already off by default.
    #[arg(
        long,
        conflicts_with = "browser_cookies",
        help = "Disable reading cookies from local browser profiles (this is the default)"
    )]
    no_browser_cookies: bool,

    #[arg(
        long,
        help = "Allow credentials to be sent to custom HTTPS provider endpoints"
    )]
    allow_custom_endpoints: bool,

    #[arg(long, help = "Disable colored output")]
    no_color: bool,

    #[arg(long, help = "Auto-refresh every non-zero N seconds")]
    watch: Option<NonZeroU64>,

    #[arg(
        long,
        default_value = "15",
        help = "Request timeout in non-zero seconds"
    )]
    timeout: NonZeroU64,

    #[arg(long, help = "List supported providers and exit")]
    list_providers: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Manage multiple accounts per provider
    Account {
        #[command(subcommand)]
        action: crate::account_cmd::AccountAction,
    },
}

pub async fn run() {
    let _ = console::Term::stdout().features().is_msys_tty();
    let cli = Cli::parse();

    if let Some(Command::Account { action }) = cli.command {
        std::process::exit(crate::account_cmd::run(action));
    }

    if cli.list_providers {
        for provider in registry::PROVIDERS {
            let default_marker = if provider.default_enabled {
                " default"
            } else {
                ""
            };
            let windows = provider
                .windows
                .iter()
                .map(window_type_label)
                .collect::<Vec<_>>()
                .join(",");
            println!(
                "{}\t{}{}\taliases: {}\twindows: {}\tauth: {}",
                provider.id.as_str(),
                provider.display_name,
                default_marker,
                provider.aliases.join(","),
                windows,
                provider.auth_methods.join(", ")
            );
        }
        return;
    }

    let provider_specs = cli
        .provider
        .iter()
        .filter(|spec| !spec.trim().is_empty())
        .cloned()
        .collect::<Vec<_>>();
    let unknown = provider_specs
        .iter()
        .filter(|spec| registry::find_by_alias(spec).is_none())
        .cloned()
        .collect::<Vec<_>>();
    if !unknown.is_empty() {
        eprintln!(
            "Unknown provider(s): {}. Known providers: {}",
            unknown.join(","),
            registry::provider_list_help()
        );
        std::process::exit(2);
    }

    let providers = if cli.all {
        registry::all_provider_ids()
    } else {
        registry::provider_ids_from_specs(&provider_specs)
    };
    if providers.is_empty() {
        eprintln!(
            "No providers selected. Known providers: {}",
            registry::provider_list_help()
        );
        std::process::exit(2);
    }

    let use_color = !cli.no_color;
    let options = FetchOptions::new(
        cli.timeout.get(),
        browser_cookie_access(&cli),
        cli.allow_custom_endpoints,
    );

    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);

    if let Some(interval) = cli.watch {
        let redraw = terminal_redraw_supported(use_color);

        let code = loop {
            if !cli.json && redraw {
                print!("\x1B[2J\x1B[H");
            }
            tokio::select! {
                code = &mut shutdown => break code,
                _ = run_once(&providers, use_color, cli.json, cli.pretty, &options) => {}
            }
            tokio::select! {
                code = &mut shutdown => break code,
                _ = tokio::time::sleep(Duration::from_secs(interval.get())) => {}
            }
        };
        exit_on_signal(code);
    } else {
        tokio::select! {
            code = &mut shutdown => exit_on_signal(code),
            any_available = run_once(&providers, use_color, cli.json, cli.pretty, &options) => {
                if !any_available {
                    std::process::exit(1);
                }
            }
        }
    }
}

/// Resolves on Ctrl+C or SIGTERM (Unix) with the exit code for it.
#[cfg(unix)]
async fn shutdown_signal() -> i32 {
    use tokio::signal::unix::{SignalKind, signal};

    let terminate = async {
        match signal(SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(error) => {
                eprintln!("Could not listen for SIGTERM: {error}");
                std::future::pending::<()>().await;
            }
        }
    };
    tokio::select! {
        result = tokio::signal::ctrl_c() => {
            if let Err(error) = result {
                eprintln!("Could not listen for Ctrl+C: {error}");
                std::future::pending::<()>().await;
            }
            130
        }
        _ = terminate => 143,
    }
}

#[cfg(not(unix))]
async fn shutdown_signal() -> i32 {
    if let Err(error) = tokio::signal::ctrl_c().await {
        eprintln!("Could not listen for Ctrl+C: {error}");
        std::future::pending::<()>().await;
    }
    130
}

/// Exits on a shutdown signal. Probes in their own process group (agy) do not
/// get the terminal's Ctrl+C or the extension's SIGTERM, so they are killed
/// here instead of outliving remaining.
fn exit_on_signal(code: i32) -> ! {
    crate::providers::antigravity::kill_running_probes();
    std::process::exit(code);
}

/// Fetches and prints the results once. Returns whether any provider is available.
async fn run_once(
    providers: &[crate::engine::snapshot::ProviderId],
    use_color: bool,
    json: bool,
    pretty: bool,
    options: &FetchOptions,
) -> bool {
    let results = if json {
        let results = crate::engine::fetch_all(providers, options).await;
        output::json::json_print_results(&results, pretty);
        results
    } else {
        let results = fetch_provider_results(providers, options).await;
        for result in &results {
            output::table::display_result(result, use_color);
        }
        println!();
        results
    };
    results
        .iter()
        .any(|result| result.status == crate::engine::snapshot::ProviderStatus::Available)
}

async fn fetch_provider_results(
    providers: &[crate::engine::snapshot::ProviderId],
    options: &FetchOptions,
) -> Vec<ProviderResult> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let total = providers.len();

    for provider in providers.iter().copied() {
        let tx = tx.clone();
        let options = options.clone();
        tokio::spawn(async move {
            let result = registry::fetch_provider(provider, &options).await;
            let _ = tx.send(result);
        });
    }
    drop(tx);

    let mut results: Vec<ProviderResult> = Vec::new();

    // Collect all provider responses before rendering. Incremental ANSI
    // redraws can be ignored or partially interpreted by terminals, leaving
    // early Ollama/Codex headers duplicated in the final output. A provider
    // kind with multiple configured accounts yields one result per account.
    let mut received = 0usize;
    while received < total {
        match rx.recv().await {
            Some(mut provider_results) => {
                received += 1;
                results.append(&mut provider_results);
            }
            None => break,
        }
    }

    results.sort_by_key(|result| result.name.clone());
    results
}

fn terminal_redraw_supported(use_color: bool) -> bool {
    if !use_color || std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    !matches!(std::env::var("TERM").ok().as_deref(), Some("dumb"))
}

fn browser_cookie_access(cli: &Cli) -> bool {
    cli.browser_cookies && !cli.no_browser_cookies
}

fn window_type_label(window_type: &WindowType) -> &'static str {
    match window_type {
        WindowType::FiveHours => "5h",
        WindowType::Daily => "daily",
        WindowType::Weekly => "weekly",
        WindowType::Monthly => "monthly",
        WindowType::Other => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_interval_must_be_non_zero() {
        assert!(Cli::try_parse_from(["remaining", "--watch", "0"]).is_err());
        assert!(Cli::try_parse_from(["remaining", "--watch", "1"]).is_ok());
    }

    #[test]
    fn pretty_output_requires_json() {
        assert!(Cli::try_parse_from(["remaining", "--pretty"]).is_err());
        assert!(Cli::try_parse_from(["remaining", "--json", "--pretty"]).is_ok());
    }

    #[test]
    fn timeout_must_be_non_zero() {
        assert!(Cli::try_parse_from(["remaining", "--timeout", "0"]).is_err());
        assert!(Cli::try_parse_from(["remaining", "--timeout", "1"]).is_ok());
    }

    #[test]
    fn browser_cookie_access_defaults_off_and_requires_opt_in() {
        let default = Cli::try_parse_from(["remaining"]).unwrap();
        assert!(!browser_cookie_access(&default));

        let explicit = Cli::try_parse_from(["remaining", "--browser-cookies"]).unwrap();
        assert!(browser_cookie_access(&explicit));

        let disabled = Cli::try_parse_from(["remaining", "--no-browser-cookies"]).unwrap();
        assert!(!browser_cookie_access(&disabled));

        assert!(
            Cli::try_parse_from(["remaining", "--browser-cookies", "--no-browser-cookies"])
                .is_err()
        );
    }

    #[test]
    fn no_color_disables_ansi_progress_redraw() {
        assert!(!terminal_redraw_supported(false));
    }
}
