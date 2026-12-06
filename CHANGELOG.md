# Changelog

## Unreleased

- Added Antigravity (agy, gemini) accounts: `remaining account add|login|remove antigravity` and `remaining account run antigravity <name> -- …` (behind the `agy-<name>` launcher). Each account runs agy with its own HOME and an unreachable D-Bus address, so its token goes to a file in that home instead of the keyring entry plain agy uses; the home links back to `~`, `~/.config` and the shared parts of `~/.gemini` (config, GEMINI.md, knowledge, brain, conversations, history, settings). Named accounts are fetched only through a probe run as that account and keep their own statusline cache (`/tmp/agy_live_quota-<name>.json`).
- GNOME menu scrolling: the scrollbar is drawn in the menu's right gutter instead of taking width from the content, so the cards keep the same width whether or not the list scrolls, and the scrolled list fades out at the top and bottom edges instead of being cut flat under the header. Reset credit rows show only the expiry, not the account path the header already shows.
- Claude limit-reset grants now show up as credits (CLI, JSON and the GNOME menu, whose panel is now titled "Reset credits"): the usage request adds `?cedar_ember=1` and identifies as `claude-cli`, because the server leaves the grant list empty (`ineligible_reason: "surface"`) for any other User-Agent. Labels name the windows a reset clears, e.g. `Reset 5h + Weekly (Fable)`.
- Stopped cancelled refreshes from orphaning the agy probe: the GNOME extension now stops `remaining` with SIGTERM (SIGKILL only after 3 seconds), `remaining` kills its running agy process groups on SIGTERM or Ctrl+C (exit codes 143 and 130, also outside `--watch`), and agy gets SIGKILL through `PR_SET_PDEATHSIG` if `remaining` dies anyway. Locking the screen, toggling a setting or the 30-second watchdog used to leave agy running in the GNOME Shell cgroup, offline waiting for its login page indefinitely.
- The GNOME extension uses the provider list `remaining` prints even when it exits 1 (no provider available), so offline the panel shows each provider's error instead of the last numbers from before the network went away, and the menu shows the reason when an update fails while older data stays on screen.
- GNOME menu fixes: scrollbars take their own space instead of covering the right column; the 'All' panel mode keeps dots round, cuts long account names instead of percentages, labels accounts by account (`C·team`), and fits the number of items to the monitor so they stop running into the clock; card account chips show the account's short name and stay visible in the dark palette; the panel and cards show the tighter of two same-type pools (Antigravity Gemini and Claude/GPT) instead of the first; negative amounts read `-$0.35`.
- GNOME extension housekeeping: declares GNOME Shell 47–49, builds vertical boxes with `orientation` where St has it (48+), launches GNOME Console with `--`, and destroys the panel meter and label that the 'All' mode had detached.
- Made the GNOME menu follow the light shell color scheme: `stylesheet-light.css` swaps the dark-only card, text, progress-track and status colors for ones that read on the light popup, and `stylesheet-dark.css` keeps the existing palette; GNOME Shell switches between them when the color scheme changes.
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
