# remaining

English | [한국어](README.ko.md)

AI quota usage from the terminal and the GNOME top bar.


## What it does

`remaining` reads usage windows and reset times from supported providers and shows them as:

- a terminal summary;
- JSON for scripts and desktop integrations;
- an optional GNOME Shell panel popup (Ubuntu);
- a cross-platform Windows system tray & macOS menu bar app (`desktop/app`).

## Providers

| Provider | Data source | Usage details |
| --- | --- | --- |
| Codex | ChatGPT OAuth usage API | 5-hour, weekly, model limits, reset credits |
| Claude | Claude Code OAuth usage API | subscription plan, 5-hour, weekly, model limits, extra usage |
| Z.ai | Z.ai quota API | 5-hour, weekly, monthly tools |
| Ollama Cloud | Ollama web session | 5-hour or hourly session, weekly |
| OpenCode Go | Go Usage API (`opencode-go` key) | 5-hour, weekly, monthly; local history is estimate-only |
| MiniMax | Token/Coding Plan API | 5-hour, weekly |
| Antigravity | Language Server / CloudCode API | Gemini and 3P models 5-hour, weekly limits |
| Devin | Devin account service (Devin CLI session) | daily, weekly, credit balances, on-demand balance |

Codex, Z.ai, Ollama Cloud, OpenCode Go, Antigravity, and Devin are enabled by default. A provider without valid credentials is reported as `auth_required`; selecting a provider does not imply that you have an active subscription.

### Multiple Claude accounts

Sign in once per account; `remaining` keeps each login fresh from then on:

```sh
remaining account add claude              # opens the Claude login in a browser
remaining account add claude --name team  # pick the name yourself
remaining account list
remaining account login claude team       # only if a login was revoked
remaining account remove claude team
```

Each account gets its own Claude Code config dir under `~/.local/share/remaining/accounts/claude/<name>` (a `CLAUDE_CONFIG_DIR`) that shares `settings.json`, skills, agents and plugins with `~/.claude`, plus a `claude-<name>` launcher in `~/.local/bin` that runs Claude Code as that account. Claude Code's own `~/.claude` login is still shown, merged with the matching account when it is one of them, and is only read, never refreshed, so a running `claude` session is never signed out. The GNOME extension has an **Add** button under Settings → Accounts.

### Multiple Antigravity (agy) accounts

```sh
remaining account add antigravity               # aliases: gemini, agy
remaining account login antigravity side        # sign an account in again
remaining account remove antigravity side
```

agy keeps a single login in the OS keyring, so each added account runs with its own HOME under `~/.local/share/remaining/accounts/antigravity/<name>` and a D-Bus address that does not connect, which makes agy keep that account's token in `<home>/.gemini/antigravity-cli/antigravity-oauth-token`. The rest of that home links back: the entries of `~` and `~/.config` (except `~/.config/antigravity`), and from `~/.gemini` the shared `config` (skills, workflows, hooks, MCP), `GEMINI.md`, knowledge, brain, conversations, history and settings. Commands agy runs through bash get the real HOME and D-Bus back via `BASH_ENV`, and links open through an `xdg-open` shim that does the same. `agy-<name>` (or `remaining account run antigravity <name> -- …`) starts agy as that account.

Other provider kinds check one account by default. To watch several accounts of one kind, list them in `~/.config/remaining/config.json`:

```json
{
  "providers": {
    "zai": [
      { "name": "team-a", "api_key_env": "ZAI_TEAM_A_KEY" },
      { "name": "team-b", "api_key_file": "~/.api-zai-team-b" }
    ]
  }
}
```

Named accounts appear as `Z.ai (team-a)` in the table and carry `account` and a stable `key` (`zai:team-a`) in JSON. See [provider details](docs/providers.md) for the full account settings per provider.

## Quick start

Requirements:

- Rust 1.86 or newer;
- Ubuntu 24.04 with GNOME Shell 46 for the included extension;
- `gnome-extensions`, `gsettings`, and `glib-compile-schemas` for extension installation.

Install the CLI:

```sh
git clone https://github.com/jsut21/remaining.git
cd remaining
cargo install --locked --path .
remaining
```

Install the GNOME extension after installing the CLI:

```sh
./desktop/gnome/install.sh
```

Log out and back in after installation or an upgrade so GNOME loads the new extension code. Remove the extension with:

```sh
./desktop/gnome/uninstall.sh
```

The CLI is not removed. Add `--purge-settings` to remove saved GNOME settings as well.

### Windows & macOS Desktop App

A Tauri v2 tray / menu bar indicator is included under `desktop/app`:

- **Display options (all configurable in Settings)**: live dual-ring tray gauge icon, hover summary tooltip, always-on-top compact floating widget, and inline menu bar text on macOS.
- **Multi-account & customization**: one-click **+ Add Claude / + Add Antigravity** under Settings → Accounts, inline card label renaming (`✎`), per-account pin to tray, and launch at login.
- **Windows Antigravity multi-account**: on Windows, `remaining` temporarily backs up and swaps the active Windows Credential Manager entry (`gemini:antigravity`) using DPAPI-encrypted storage so multiple `agy` logins can be added and queried safely.

```sh
cargo install --locked --path .
cd desktop/app
npm install
npm run tauri build
```

## GNOME

The included GNOME Shell extension is the desktop integration for Ubuntu 24.04 and GNOME Shell 46.

<p align="center">
  <img src="docs/media/remaining-gnome-demo.gif" alt="Remaining GNOME demo" width="440">
</p>

<p align="center">
  <a href="docs/media/remaining-gnome-demo.mp4">Download the original MP4 demo</a>
</p>

## CLI

```sh
remaining
remaining --json
remaining --json --pretty
remaining --provider codex,zai,ollama
remaining --all
remaining --list-providers
remaining --watch 300
```

Browser-cookie access is disabled by default. Enable it explicitly for providers that support it:

```sh
remaining --browser-cookies
```

Custom provider endpoints are restricted to official HTTPS domains by default. Only enable custom endpoints when you trust the destination:

```sh
remaining --provider zai --allow-custom-endpoints
```

Run `remaining --help` for all options.

## Data and privacy

- Only selected providers are queried.
- Browser-cookie access is off by default, requires `--browser-cookies`, and is limited to supported provider domains.
- Provider environment variables and local credential files may be read when needed.
- Credentials are not included in terminal or JSON output.
- Plain HTTP and URLs containing embedded credentials are rejected.
- Unknown usage is returned as `null`, never as a made-up 100% remaining value.

See [provider details](docs/providers.md) before enabling additional providers. Do not include authentication files or unredacted output in bug reports.

## JSON

Every provider result uses `schema_version: 2`. Unknown quota values use:

```json
{
  "remaining_percent": null,
  "used_percent": null,
  "usage_known": false
}
```

Consumers should not display unknown usage as 100% remaining. The full schema is [schemas/remaining.schema.json](schemas/remaining.schema.json).

## Status

This is an early Linux/GNOME-focused project. Provider APIs and response formats can change without notice, so values are best effort and may differ temporarily from a provider dashboard.

The project is unofficial and is not affiliated with OpenAI, Anthropic, Z.ai, Ollama, OpenCode, or MiniMax.

More implementation notes are in [docs](docs/).

## License

MIT. See [LICENSE](LICENSE).
