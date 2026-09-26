use crate::engine::snapshot::{
    CreditBalance, ProviderResult, ProviderStatus, QuotaWindow, UsageMetric,
};
use crate::utils::progress_bar;
use console::Style;

fn format_reset(window: &QuotaWindow) -> String {
    if let Some(ref s) = window.resets_at_str {
        return format!("resets {}", s);
    }
    if let Some(dt) = window
        .resets_at_epoch
        .and_then(|epoch| chrono::DateTime::from_timestamp(epoch, 0))
    {
        let now = chrono::Utc::now();
        let diff = dt.signed_duration_since(now);
        if diff.num_seconds() > 0 {
            let total_hours = diff.num_hours();
            let days = total_hours / 24;
            let hours = total_hours % 24;
            let mins = diff.num_minutes() % 60;
            if days > 0 {
                return format!("resets in {}d {}h", days, hours);
            }
            if hours > 0 {
                return format!("resets in {}h {}m", hours, mins);
            }
            return format!("resets in {}m", diff.num_minutes());
        }
        return format!(
            "resets {}",
            dt.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M")
        );
    }
    String::new()
}

/// Prints one provider block and returns the number of terminal lines written.
pub fn display_result(result: &ProviderResult, use_color: bool) -> usize {
    let green = Style::new().green();
    let yellow = Style::new().yellow();
    let red = Style::new().red();
    let bold = Style::new().bold();
    let dim = Style::new().dim();

    let any_exhausted = result
        .windows
        .iter()
        .any(|window| window.used_percent.is_some_and(|used| used >= 100.0));

    let status_icon = match result.status {
        ProviderStatus::Available if any_exhausted => "🚫",
        ProviderStatus::Available => "✅",
        ProviderStatus::AuthRequired => "🔐",
        ProviderStatus::NetworkError => "🌐",
        ProviderStatus::Unavailable => "⚠️",
    };

    let plan_str = result
        .plan
        .as_ref()
        .map(|p| format!(" ({})", p))
        .unwrap_or_default();

    let mut lines = 0usize;

    println!();
    lines += 1;
    if use_color {
        println!(
            "  {} {}{}",
            status_icon,
            bold.apply_to(&result.name),
            dim.apply_to(&plan_str),
        );
    } else {
        println!("  {} {}{}", status_icon, result.name, plan_str);
    }
    lines += 1;

    if result.status != ProviderStatus::Available {
        if let Some(err) = &result.error {
            if use_color {
                println!("     {}", red.apply_to(err));
            } else {
                println!("     {}", err);
            }
            lines += 1;
        }
        return lines;
    }

    let blocked = crate::engine::blocking::blocked_by(result.provider, &result.windows);
    for (window, blocker) in result.windows.iter().zip(&blocked) {
        let Some(pct) = window.used_percent else {
            let reset_str = format_reset(window);
            let reset_display = if reset_str.is_empty() {
                String::new()
            } else {
                format!("  {}", reset_str)
            };
            println!(
                "     {:15} [usage unavailable]{}",
                window.label, reset_display
            );
            lines += 1;
            continue;
        };
        let pct_label = format_percent(pct);
        let (bar_color, pct_str) = if blocker.is_some() {
            (&dim, dim.apply_to(format!("{}%", pct_label)))
        } else if pct >= 90.0 {
            (&red, red.apply_to(format!("{}%", pct_label)))
        } else if pct >= 70.0 {
            (&yellow, yellow.apply_to(format!("{}%", pct_label)))
        } else {
            (&green, green.apply_to(format!("{}%", pct_label)))
        };

        let mut reset_str = format_reset(window);
        if let Some(index) = blocker {
            let note = format!("blocked: {} used up", result.windows[*index].label);
            reset_str = if reset_str.is_empty() {
                note
            } else {
                format!("{} · {}", reset_str, note)
            };
        }

        if use_color {
            let reset_display = if reset_str.is_empty() {
                String::new()
            } else {
                format!("  {}", dim.apply_to(&reset_str))
            };
            println!(
                "     {:15} [{}] {:<5}{}",
                window.label,
                bar_color.apply_to(progress_bar(pct, 20)),
                pct_str,
                reset_display,
            );
        } else {
            let pct_display = format!("{}%", pct_label);
            let reset_display = if reset_str.is_empty() {
                String::new()
            } else {
                format!("  {}", reset_str)
            };
            println!(
                "     {:15} [{}] {:<5}{}",
                window.label,
                progress_bar(pct, 20),
                pct_display,
                reset_display,
            );
        }
        lines += 1;
    }

    for credit in &result.credits {
        println!("     {:15} {}", credit.label, credit_value(credit));
        lines += 1;
    }

    for metric in &result.metrics {
        println!("     {:15} {}", metric.label, metric_value(metric));
        lines += 1;
    }

    lines
}

fn credit_value(credit: &CreditBalance) -> String {
    let remaining = credit
        .remaining
        .map(|v| v.to_string())
        .unwrap_or_else(|| "?".to_string());
    let mut value = match credit.total {
        Some(total) => format!("{} / {} {}", remaining, total, credit.unit.as_str()),
        None => format!("{} {}", remaining, credit.unit.as_str()),
    };
    if let Some(expires) = credit
        .expires_at_epoch
        .and_then(|epoch| chrono::DateTime::from_timestamp(epoch, 0))
    {
        value.push_str(&format!(
            "  expires {}",
            expires.with_timezone(&chrono::Local).format("%Y-%m-%d")
        ));
    }
    value
}

fn metric_value(metric: &UsageMetric) -> String {
    let mut value = format!("{} {}", trim_float(metric.value), metric.unit.as_str());
    if let Some(ref period) = metric.period {
        value.push_str(&format!(" ({})", period));
    }
    value
}

fn trim_float(value: f64) -> String {
    if (value - value.round()).abs() < 0.005 {
        format!("{:.0}", value)
    } else {
        format!("{:.2}", value)
    }
}

fn format_percent(percent: f64) -> String {
    if (percent - percent.round()).abs() < 0.05 {
        format!("{:.0}", percent)
    } else {
        format!("{:.1}", percent)
    }
}
