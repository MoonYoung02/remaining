# Changelog

## Unreleased

- Bounded the `agy --print /usage` probe: it runs in its own process group that is killed when it finishes or `--timeout` passes, gets `AGY_STATUSLINE_NESTED=1` so a statusline that falls back to `remaining` does not call it again, and sees a no-op `xdg-open` so a logged-out agy cannot open login pages. Offline, the remaining → agy → statusline → remaining loop had filled the GNOME Shell cgroup with thousands of processes and OAuth tabs until systemd-oomd killed the session.
- Added Antigravity fallbacks for when no Language Server answers: the quota the agy statusline caches in `/tmp/agy_live_quota.json` (used while under two minutes old) and `agy --print /usage`. The parser reads the statusline `quota` map and the structured `command.data` groups of the CLI output (its `response` is a text table), the Language Server probe sends a CSRF token from `ANTIGRAVITY_CSRF_TOKEN` or the account's `csrf_token`, and Gemini windows sort first.
- Marked quota windows that an exhausted window makes unusable (e.g. Devin daily 96% while weekly is used up): JSON `blocked_by`, a table note, and a grey bar with a "Blocked" note in the GNOME menu. Reported percentages are unchanged; model-scoped limits, Z.ai tool calls and Antigravity model groups only block their own pool.
- Fixed Devin and Antigravity showing an exhausted quota window as missing or unknown: proto3 JSON omits a zero remaining value, so a window with a reset time but no percentage now reads as 0% remaining (Devin on extra usage previously showed only the daily window).
- Added the Devin provider: Devin CLI session credentials (`~/.local/share/devin/credentials.toml`, `DEVIN_API_TOKEN`) query the account service for daily and weekly quota percentages, credit balances, and the on-demand balance.
- Added `remaining account add|list|login|remove` for any number of Claude accounts: each signs in once into its own `CLAUDE_CONFIG_DIR`, gets a `claude-<name>` launcher, and is refreshed by `remaining`; Claude Code's own login is read-only and merged with the matching account by account/organization UUID.
- Added a stable per-account `key` to JSON output; the GNOME extension selects and pins accounts by key, shows the account in panel labels, refreshes when the account config changes, and has an Add account button.
- Switched Claude token refresh to the current OAuth endpoint and scope-preserving request, recording refresh-token expiry.
- Added named multi-account support per provider kind via `~/.config/remaining/config.json` (`providers.<kind>.accounts` or a bare list), with per-account credential overrides and an `account` label in JSON output.
- Added JSON snapshot schema v2 with explicit unknown-usage semantics.
- Added provider parsers and regression fixtures for six providers.
- Added Claude Code OAuth subscription, 5-hour, weekly, scoped-model, and extra-usage parsing.
- Added Codex OAuth refresh, named-limit deduplication, and reset-credit inventory.
- Improved Z.ai unit-derived percentages and tool metrics.
- Distinguished Ollama hourly usage from 5-hour sessions.
- Filtered OpenCode local history by provider and marked estimated limits synthetic.
- Added current and legacy MiniMax plan fallbacks.
- Enabled supported browser-cookie reads for selected providers by default, with `--no-browser-cookies` as an explicit opt-out.
- Kept custom endpoints opt-in and restricted credential-bearing overrides to official HTTPS domains by default.
- Rejected unknown providers and zero-second watch intervals.
- Removed absolute local paths and endpoint queries from source labels.
- Added GNOME provider/privacy settings and migrated to `remaining@jsut21.github.io`.
- Deferred closed-menu rendering, added a subprocess watchdog, fixed enabled/disabled extension-state cleanup, and stopped live-reloading extension code during installation.
- Hardened GNOME lock/unlock lifecycle handling with delayed refreshes, idempotent teardown, and complete source and subprocess cleanup.
- Added GNOME install, migration, and uninstall scripts.
- Added CI, dependency updates, RustSec auditing, package metadata, and public documentation.
