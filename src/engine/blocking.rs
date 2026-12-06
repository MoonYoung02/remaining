//! Which quota windows are currently unusable because another one ran out.
//!
//! Providers enforce their windows together: with the weekly quota used up, a
//! daily window that still shows 96% cannot be spent. The raw percentages stay
//! as reported; this only names the exhausted window that blocks each one.

use super::snapshot::{ProviderId, QuotaWindow, WindowType};

/// Which requests a window limits.
#[derive(Debug, PartialEq, Eq)]
enum Scope<'a> {
    /// Every request of the provider (`5h`, `Weekly`).
    General,
    /// Requests of one model family, still also counted by general windows
    /// (`Weekly (Fable)`, Codex/MiniMax per-model limits).
    Scoped(&'a str),
    /// A separate pool that neither blocks nor is blocked by the others
    /// (Z.ai tool calls, each Antigravity model group).
    Independent(&'a str),
}

fn scope(provider: ProviderId, window: &QuotaWindow) -> Scope<'_> {
    let label = window.label.trim();
    match provider {
        ProviderId::Zai if window.wtype == WindowType::Monthly => Scope::Independent("tools"),
        // Antigravity model groups are independent: primary Gemini windows use
        // "Gemini 5-hour" / "Gemini weekly", while other pools use parenthesized
        // groups like "5-hour (Claude/GPT)" / "Weekly (Gemini 4 Argon)".
        ProviderId::Antigravity => {
            if let Some((_, group)) = label
                .strip_suffix(')')
                .and_then(|rest| rest.rsplit_once('('))
                .filter(|(_, group)| !group.trim().is_empty())
            {
                Scope::Independent(group.trim())
            } else {
                Scope::Independent(label.rsplit_once(' ').map_or(label, |(group, _)| group))
            }
        }
        _ => match label
            .strip_suffix(')')
            .and_then(|rest| rest.rsplit_once('('))
        {
            Some((_, group)) if !group.trim().is_empty() => Scope::Scoped(group.trim()),
            _ => Scope::General,
        },
    }
}

fn exhausted(window: &QuotaWindow) -> bool {
    window.used_percent.is_some_and(|used| used >= 100.0)
}

fn blocks(blocker: &Scope, target: &Scope) -> bool {
    match (blocker, target) {
        (Scope::General, Scope::General | Scope::Scoped(_)) => true,
        (Scope::Scoped(a), Scope::Scoped(b)) | (Scope::Independent(a), Scope::Independent(b)) => {
            a == b
        }
        _ => false,
    }
}

/// For each window, the index of an exhausted window that blocks it. When
/// several do, the one that resets last is named, since it lifts last.
pub fn blocked_by(provider: ProviderId, windows: &[QuotaWindow]) -> Vec<Option<usize>> {
    let scopes: Vec<_> = windows
        .iter()
        .map(|window| scope(provider, window))
        .collect();
    windows
        .iter()
        .enumerate()
        .map(|(index, window)| {
            if exhausted(window) || window.used_percent.is_none() {
                return None;
            }
            windows
                .iter()
                .enumerate()
                .filter(|(other, blocker)| {
                    *other != index && exhausted(blocker) && blocks(&scopes[*other], &scopes[index])
                })
                .max_by_key(|(_, blocker)| blocker.resets_at_epoch.unwrap_or(i64::MAX))
                .map(|(other, _)| other)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(label: &str, wtype: WindowType, used: f64) -> QuotaWindow {
        QuotaWindow {
            wtype,
            label: label.to_string(),
            used_percent: Some(used),
            limit: 100,
            remaining: (100.0 - used) as i64,
            resets_at_epoch: None,
            resets_at_str: None,
            has_real_remaining: false,
            is_synthetic: false,
        }
    }

    #[test]
    fn exhausted_weekly_blocks_the_daily_window() {
        let windows = [
            window("Daily", WindowType::Daily, 4.0),
            window("Weekly", WindowType::Weekly, 100.0),
        ];
        assert_eq!(blocked_by(ProviderId::Devin, &windows), vec![Some(1), None]);
    }

    #[test]
    fn nothing_is_blocked_while_every_window_has_quota() {
        let windows = [
            window("5h", WindowType::FiveHours, 99.0),
            window("Weekly", WindowType::Weekly, 40.0),
        ];
        assert_eq!(blocked_by(ProviderId::Claude, &windows), vec![None, None]);
    }

    #[test]
    fn a_model_scoped_limit_only_blocks_its_own_model() {
        let windows = [
            window("5h", WindowType::FiveHours, 10.0),
            window("Weekly", WindowType::Weekly, 20.0),
            window("Weekly (Fable)", WindowType::Weekly, 100.0),
            window("5h (Fable)", WindowType::FiveHours, 30.0),
        ];
        assert_eq!(
            blocked_by(ProviderId::Claude, &windows),
            vec![None, None, None, Some(2)]
        );
    }

    #[test]
    fn a_general_limit_blocks_model_scoped_limits_too() {
        let windows = [
            window("Weekly", WindowType::Weekly, 100.0),
            window("Weekly (Fable)", WindowType::Weekly, 5.0),
        ];
        assert_eq!(
            blocked_by(ProviderId::Claude, &windows),
            vec![None, Some(0)]
        );
    }

    #[test]
    fn zai_tool_calls_are_a_separate_pool() {
        let windows = [
            window("5h", WindowType::FiveHours, 100.0),
            window("Weekly", WindowType::Weekly, 75.0),
            window("Monthly tools", WindowType::Monthly, 0.0),
        ];
        assert_eq!(
            blocked_by(ProviderId::Zai, &windows),
            vec![None, Some(0), None]
        );
    }

    #[test]
    fn antigravity_model_groups_do_not_block_each_other() {
        let windows = [
            window("Gemini 5-hour", WindowType::FiveHours, 100.0),
            window("Gemini weekly", WindowType::Weekly, 50.0),
            window("5-hour (Claude/GPT)", WindowType::FiveHours, 10.0),
            window("Weekly (Claude/GPT)", WindowType::Weekly, 100.0),
            window("Weekly (Gemini 4 Argon)", WindowType::Weekly, 0.0),
        ];
        assert_eq!(
            blocked_by(ProviderId::Antigravity, &windows),
            vec![None, Some(0), Some(3), None, None]
        );
    }

    #[test]
    fn the_latest_resetting_blocker_is_named() {
        let mut five = window("5h", WindowType::FiveHours, 100.0);
        five.resets_at_epoch = Some(100);
        let mut weekly = window("Weekly", WindowType::Weekly, 100.0);
        weekly.resets_at_epoch = Some(900);
        let windows = [
            five,
            weekly,
            window("Weekly (Fable)", WindowType::Weekly, 0.0),
        ];
        assert_eq!(blocked_by(ProviderId::Claude, &windows)[2], Some(1));
    }

    #[test]
    fn unknown_usage_is_never_marked_blocked() {
        let mut unknown = window("Daily", WindowType::Daily, 0.0);
        unknown.used_percent = None;
        let windows = [unknown, window("Weekly", WindowType::Weekly, 100.0)];
        assert_eq!(blocked_by(ProviderId::Devin, &windows), vec![None, None]);
    }
}
