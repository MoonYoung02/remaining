# Providers

Provider extraction is best effort because several sources are undocumented or intended for first-party clients. Only providers selected on the CLI or in GNOME are queried.

## Codex

Reads `~/.codex/auth.json`, refreshes OAuth credentials after eight days when a refresh token exists, and calls the ChatGPT usage endpoint. Reports 5-hour, weekly, named model limits, and reset-credit inventory when present.

The auth file can be updated during token refresh. Replacement is staged with user-only permissions.

## Claude

Reads Claude Code OAuth credentials from `~/.claude/.credentials.json` and calls Anthropic's OAuth usage endpoint. Reports the subscription type, 5-hour and weekly windows, model-scoped weekly limits, and extra-usage spending when present.

The credential must include the `user:profile` scope. Expired or rejected credentials are not rewritten by `remaining`; run `claude` to refresh the login or `claude setup-token` when the scope is missing.

Claude is optional rather than default-enabled. Select it with:

```sh
remaining --provider claude
```

## Z.ai

Credential priority:

- `ZAI_API_KEY`, `Z_AI_API_KEY`, or `ZHIPU_API_KEY`
- `~/.api-zai`
- the Z.ai entry in `~/.local/share/opencode/auth.json`

Reports token and tools windows returned by the quota API. Unit counts are derived from `usage`, `currentValue`, and `remaining` when possible; missing values remain unknown. Tool-level `usageDetails` are exposed as metrics.

Endpoint and team overrides include `Z_AI_API_HOST`, `ZAI_API_HOST`, `Z_AI_QUOTA_URL`, `ZAI_QUOTA_URL`, and the organization/project variables in the source.

By default, credentials are sent only to HTTPS hosts under `z.ai`, `bigmodel.cn`, or `zhipuai.cn`. A non-official HTTPS override requires `--allow-custom-endpoints`. Plain HTTP and URLs containing credentials are always rejected.

## Ollama Cloud

Credential priority:

- `OLLAMA_COOKIE_HEADER` or `OLLAMA_SESSION_COOKIE`
- `~/.config/ollama-usage/session`
- Firefox cookies for `ollama.com`, only when `--browser-cookies` is passed

Chunked session cookies are sent together. The provider parses plan, session or hourly usage, weekly usage, and reset times. Only a response labeled `Session usage` is mapped to a 5-hour window; an hourly response remains an unspecified-duration lane.

## OpenCode Go

The server-side Go Usage API is attempted first:

1. `GET https://opencode.ai/zen/go/v1/usage` with `OPENCODE_GO_API_KEY`, `OPENCODE_API_KEY`, `apiKey` in the quota config, or the `opencode-go` entry in `~/.local/share/opencode/auth.json`.
2. Authenticated workspace page at `https://opencode.ai/workspace/{workspace}/go` as a compatibility fallback.
3. Local SQLite history at `~/.local/share/opencode/opencode.db` only when no remote credential is configured.

Workspace and cookie inputs include environment variables and `~/.config/opencode-quota/opencode-go.json`. Firefox and Chrome cookie access is attempted only when `--browser-cookies` is passed; a browser-imported cookie resolves its workspace rather than reusing a cached workspace from another login.

The Usage API reports server-side rolling, weekly, and monthly windows. If it and the workspace fallback cannot produce windows, the provider is unavailable instead of silently showing a stale local value. The local reader counts only assistant messages whose `providerID` is `opencode-go`; it maps cost to estimate windows based on the service's current limits, and these windows are marked synthetic rather than provider-reported quota.

## MiniMax

Credential priority includes MiniMax API key environment variables, `~/.api-minimax`, and the MiniMax entry in OpenCode auth. Manual cookie headers can be supplied with `MINIMAX_COOKIE_HEADER` or `MINIMAX_COOKIE`. Firefox profile scanning happens only when `--browser-cookies` is passed.

The provider tries the current Token Plan API, the legacy Coding Plan API, and the China API after a global credential rejection. Endpoint overrides include `MINIMAX_CODING_PLAN_URL`, `MINIMAX_WEB_REMAINS_URL`, `MINIMAX_REMAINS_URL`, and `MINIMAX_HOST`.

By default, credentials are sent only to HTTPS hosts under `minimax.io` or `minimaxi.com`. Other HTTPS endpoints require `--allow-custom-endpoints`; plain HTTP and URLs containing credentials are always rejected.

## Antigravity

Antigravity reports quota for Google Gemini models and third-party models (Claude and GPT) orchestrated through Google Antigravity.

Discovery priority:

1. `ANTIGRAVITY_LS_ADDRESS` environment variable
2. Local Antigravity CLI Language Server (discovered via `~/.gemini/antigravity-cli/log/cli-*.log`)
3. Antigravity IDE Language Server (discovered via `~/.config/Antigravity/logs/*/ls-main.log`)
4. Standalone Google CloudCode API with OAuth access token in `~/.gemini/oauth_creds.json`

Reports 5-hour rolling sprint windows, weekly baseline caps, and reset timestamps per model group (Gemini Models, Claude and GPT models).

When no Language Server answers, `remaining` runs `agy` itself to ask for usage, at most once every 30 minutes per account, and shows the last answer in between. Every agy run also starts agy's self-updater, which on Windows briefly opens a console window that `remaining` cannot hide. Change the gap with `cli_probe_interval_secs` on the Antigravity account or `REMAINING_AGY_PROBE_INTERVAL_SECS` (seconds), and turn the probe off with `"cli_probe": false` or a gap of `0`; quota from a running agy session or the Antigravity IDE still shows up.

## Devin

Reads the Devin CLI session token (`windsurf_api_key`) and `api_server_url` from `~/.local/share/devin/credentials.toml`, and `org_id` from `~/.config/devin/config.json`. A token can also come from `DEVIN_API_TOKEN`, `DEVIN_SESSION_TOKEN`, or `DEVIN_API_KEY`.

The provider calls the Devin account service (`SeatManagementService/GetUserStatus`, Connect-RPC over HTTPS) and reports the self-serve **daily** and **weekly** quota percentages with their reset times, prompt/flow/flex credit balances when the plan meters them (`-1` means unlimited and is not shown), and the on-demand overage balance as a USD metric.

## Multiple accounts

Each provider kind defaults to one implicit account — the same credential discovery described above. To query several accounts of one kind, name them in `~/.config/remaining/config.json` (or point `$REMAINING_CONFIG` at another file):

```json
{
  "providers": {
    "claude": {
      "accounts": [
        { "name": "personal" },
        { "name": "work", "credentials_file": "~/claude-work/.credentials.json" }
      ]
    },
    "devin": [
      { "name": "main" },
      { "name": "client", "credentials_file": "~/devin-client/credentials.toml", "config_file": "~/devin-client/config.json" }
    ],
    "zai": [
      { "name": "team-a", "api_key_env": "ZAI_TEAM_A_KEY" },
      { "name": "team-b", "api_key_file": "~/.api-zai-team-b" }
    ]
  }
}
```

Provider entries accept three forms:

- `{ "accounts": [...] }` or a bare `[...]` list — one entry per account; add `"include_default": true` to also check the provider's own login (e.g. `~/.claude`) first
- `{ ...settings }` — a single account (the original form)
- an absent provider key — the implicit default account, unchanged from before

Every account accepts a `name` (shown as `Provider (name)`, in JSON `account`, and as the stable JSON `key` `provider:name`) plus provider-specific overrides. A provider with an entry in the config is checked by default. Supported keys: `config_dir` (claude: a `CLAUDE_CONFIG_DIR`), `refresh` (claude: `true` lets `remaining` refresh a login outside its own account dirs), `credentials_file`/`auth_file` (codex, claude, antigravity, devin), `api_key`/`api_key_env`/`api_key_file` (zai, minimax, opencode), `organization_id`/`project_id`/`quota_url`/`api_host` (zai), `session_cookie`/`cookie_header`/`session_file` (ollama), `cookie_header`/`workspace_id`/`config_file` (opencode), `plan` (minimax), `ls_address`/`cli_probe`/`cli_probe_interval_secs` (antigravity), and `token`/`token_env`/`credentials_file`/`config_file`/`api_server_url`/`org_id` (devin). Settings take precedence over environment variables and default files.

### Claude accounts

`remaining account add claude` signs in through `claude auth login` with a fresh `CLAUDE_CONFIG_DIR` under `~/.local/share/remaining/accounts/claude/<name>` (override the base with `$REMAINING_DATA_DIR`) and records `{ "name", "config_dir" }` in the config. The account is identified by the account and organization UUIDs in that dir's `.claude.json` (falling back to `/api/oauth/profile`), so the same email in a personal and a Team organization counts as two accounts, and the default `~/.claude` login is merged into the named account it matches.

Token refresh follows ownership. Logins inside `remaining`'s account dirs are refreshed here, serialized by a lock file beside `.credentials.json`, with rotated refresh tokens written back. Claude Code's own login and any other `config_dir` are only read; when their access token expires, run `claude` once, or opt in to refreshing with an account like `{ "name": "main", "config_dir": "~/.claude", "refresh": true }` (in place of `"include_default": true`). `remaining account list` shows how long each refresh token stays valid.

The default login is `$CLAUDE_CONFIG_DIR` when set, else `~/.claude`. A `CLAUDE_CONFIG_DIR` inside `remaining`'s account dirs (a session started for a named account) is ignored here, so running `remaining` from such a session still checks `~/.claude`.

