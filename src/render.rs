use crate::store::{AccountRecord, QuotaBucket};
use chrono::{DateTime, Local, Utc};
use std::fmt::Write;

#[derive(Debug, Clone, Copy)]
pub struct RenderOptions {
    pub color: bool,
}

const RESET: &str = "\x1b[0m";
const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const MAGENTA: &str = "\x1b[35m";
const BOLD_GREEN: &str = "\x1b[1;32m";
const BOLD_CYAN: &str = "\x1b[1;36m";

fn paint(s: &str, code: &str, opts: RenderOptions) -> String {
    if opts.color {
        format!("{code}{s}{RESET}")
    } else {
        s.to_owned()
    }
}

fn pct_color(fraction: f64) -> &'static str {
    if fraction >= 0.50 {
        GREEN
    } else if fraction >= 0.20 {
        YELLOW
    } else {
        RED
    }
}

pub fn render_progress_bar(fraction: f64, width: usize) -> String {
    let clamped = fraction.clamp(0.0, 1.0);
    let filled = (clamped * width as f64).round() as usize;
    let empty = width.saturating_sub(filled);
    let mut s = String::with_capacity(width * 3);
    for _ in 0..filled {
        s.push('█');
    }
    for _ in 0..empty {
        s.push('░');
    }
    s
}

pub fn format_reset(bucket: &QuotaBucket, now: DateTime<Utc>) -> String {
    if bucket.disabled {
        return "disabled".into();
    }
    let Some(reset_time) = bucket.reset_time else {
        return match bucket.reset_in_seconds {
            Some(0) => "(ready)".into(),
            Some(secs) if secs > 0 => format!("(resets in {})", format_duration_short(secs)),
            _ => String::new(),
        };
    };

    if reset_time.timestamp() <= 0 {
        return "(ready)".into();
    }

    let delta = (reset_time - now).num_seconds();
    if delta <= 0 {
        if bucket.remaining_fraction.map(|f| f >= 0.999).unwrap_or(false)
            && bucket.reset_in_seconds.unwrap_or(0) == 0
        {
            return "(ready)".into();
        }
        return "(reset elapsed)".into();
    }

    if delta < 24 * 3600 {
        format!("(resets in {})", format_duration_short(delta))
    } else {
        let local: DateTime<Local> = reset_time.with_timezone(&Local);
        format!("({})", local.format("%b %d %H:%M"))
    }
}

fn format_duration_short(total_secs: i64) -> String {
    let secs = total_secs.max(0);
    let days = secs / 86400;
    let hours = (secs % 86400) / 3600;
    let mins = (secs % 3600) / 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {mins:02}m")
    } else if mins > 0 {
        format!("{mins}m")
    } else {
        "<1m".into()
    }
}

fn format_age(fetched_at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = (now - fetched_at).num_seconds().max(0);
    if secs < 45 {
        "just now".into()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86400)
    }
}

fn format_bucket_inline(label: &str, bucket: &QuotaBucket, now: DateTime<Utc>, opts: RenderOptions) -> String {
    let prefix = if label.is_empty() {
        String::new()
    } else {
        format!("{} ", paint(label, DIM, opts))
    };
    if bucket.disabled {
        let status = paint("disabled", RED, opts);
        return format!("{prefix}{status}");
    }
    let reset_raw = format_reset(bucket, now);
    let reset_colored = if reset_raw == "(reset elapsed)" {
        paint(&reset_raw, CYAN, opts)
    } else {
        paint(&reset_raw, DIM, opts)
    };

    if let Some(frac) = bucket.remaining_fraction {
        let clamped = frac.clamp(0.0, 1.0);
        let pct = (clamped * 100.0).round() as u32;
        let bar = render_progress_bar(clamped, 10);
        let color = pct_color(clamped);
        let bar_pct = paint(&format!("{bar} {pct:>3}%"), color, opts);
        let reset_padded = format!("{reset_raw:<18}");
        let reset_styled = if reset_raw == "(reset elapsed)" {
            paint(&reset_padded, CYAN, opts)
        } else {
            paint(&reset_padded, DIM, opts)
        };
        format!("{prefix}{bar_pct}  {reset_styled}")
    } else if let Some(amt) = bucket.remaining_amount {
        let val = paint(&format!("{amt:.0} left"), GREEN, opts);
        format!("{prefix}{val}  {reset_colored}")
    } else {
        format!("{prefix}{}  {reset_colored}", paint("n/a", DIM, opts))
    }
}

fn short_plan(acc: &AccountRecord) -> String {
    let base = match acc.plan_tier.as_deref() {
        Some(p) => {
            let trimmed = p.trim();
            if let Some(rest) = trimmed.strip_prefix("Google AI ") {
                rest.to_owned()
            } else {
                trimmed.to_owned()
            }
        }
        None => "-".into(),
    };
    if let Some(ws) = acc.account_name.as_deref().filter(|s| !s.trim().is_empty()) {
        format!("{base} ({ws})")
    } else {
        base
    }
}

fn compact_pct(acc: &AccountRecord, key: &str) -> String {
    match acc.quota.as_ref().and_then(|q| q.buckets.get(key)) {
        Some(b) if b.disabled => " dis".into(),
        Some(b) => match b.remaining_fraction {
            Some(f) => format!("{:>3}%", (f.clamp(0.0, 1.0) * 100.0).round() as u32),
            None => "  - ".into(),
        },
        None => "  - ".into(),
    }
}

pub fn render_section_header(title: &str, count: usize, opts: RenderOptions) -> String {
    let label = format!("━━ {title} ({count} saved) ");
    let pad = 74usize.saturating_sub(label.chars().count());
    let line = format!("{label}{}", "━".repeat(pad));
    format!("{}\n", paint(&line, BOLD_CYAN, opts))
}

pub fn render_account_card(
    index_1based: usize,
    acc: &AccountRecord,
    is_active: bool,
    now: DateTime<Utc>,
    opts: RenderOptions,
) -> String {
    let mut out = String::new();

    let idx_label = if index_1based == 0 {
        "--".to_owned()
    } else {
        format!("{index_1based:02}")
    };
    let idx_str = paint(&idx_label, BOLD, opts);
    let dot = if is_active {
        paint("●", BOLD_GREEN, opts)
    } else {
        " ".into()
    };
    let alias_raw = acc.alias.as_deref().unwrap_or("-");
    let alias_padded = format!("{alias_raw:<12}");
    let alias_styled = if acc.alias.is_some() {
        paint(&alias_padded, BOLD_CYAN, opts)
    } else {
        paint(&alias_padded, DIM, opts)
    };
    let email_padded = format!("{:<32}", acc.email);
    let email_styled = if is_active {
        paint(&email_padded, BOLD, opts)
    } else {
        email_padded
    };
    let tier_base = acc
        .plan_tier
        .as_deref()
        .or(acc.auth_method.as_deref())
        .unwrap_or("-");
    let tier_full = if let Some(ws) = acc.account_name.as_deref().filter(|s| !s.trim().is_empty()) {
        format!("{tier_base} ({ws})")
    } else {
        tier_base.to_owned()
    };
    let tier_styled = paint(&tier_full, MAGENTA, opts);
    let active_badge = if is_active {
        format!("  {}", paint("[active]", BOLD_GREEN, opts))
    } else {
        String::new()
    };

    let _ = writeln!(
        out,
        "  {idx_str}  {dot} {alias_styled} {email_styled} {tier_styled}{active_badge}"
    );

    match &acc.quota {
        None => {
            let msg = paint(
                "Quota not fetched yet — run 'agy-auth refresh'",
                DIM,
                opts,
            );
            let _ = writeln!(out, "      {msg}");
        }
        Some(snapshot) => {
            let mut rendered_keys: Vec<&str> = Vec::new();
            let mut has_elapsed = false;

            // Group 1: Gemini
            let g5 = snapshot.buckets.get("gemini-5h");
            let gw = snapshot.buckets.get("gemini-weekly");
            if g5.is_some() || gw.is_some() {
                rendered_keys.push("gemini-5h");
                rendered_keys.push("gemini-weekly");
                let left = g5
                    .map(|b| {
                        if format_reset(b, now) == "(reset elapsed)" {
                            has_elapsed = true;
                        }
                        format_bucket_inline("5h", b, now, opts)
                    })
                    .unwrap_or_default();
                let right = gw
                    .map(|b| {
                        if format_reset(b, now) == "(reset elapsed)" {
                            has_elapsed = true;
                        }
                        format_bucket_inline("Weekly", b, now, opts)
                    })
                    .unwrap_or_default();
                let grp = paint(&format!("{:<9}", "Gemini"), BOLD, opts);
                let _ = writeln!(out, "      {grp} {left}  {right}");
            }

            // Group 2: 3P / Claude & GPT
            let t5 = snapshot.buckets.get("3p-5h");
            let tw = snapshot.buckets.get("3p-weekly");
            if t5.is_some() || tw.is_some() {
                rendered_keys.push("3p-5h");
                rendered_keys.push("3p-weekly");
                let left = t5
                    .map(|b| {
                        if format_reset(b, now) == "(reset elapsed)" {
                            has_elapsed = true;
                        }
                        format_bucket_inline("5h", b, now, opts)
                    })
                    .unwrap_or_default();
                let right = tw
                    .map(|b| {
                        if format_reset(b, now) == "(reset elapsed)" {
                            has_elapsed = true;
                        }
                        format_bucket_inline("Weekly", b, now, opts)
                    })
                    .unwrap_or_default();
                let grp = paint(&format!("{:<9}", "3P/Other"), BOLD, opts);
                let _ = writeln!(out, "      {grp} {left}  {right}");
            }

            // Group 3: Codex (5h + Weekly)
            let c5 = snapshot.buckets.get("codex-5h");
            let cw = snapshot.buckets.get("codex-weekly");
            if c5.is_some() || cw.is_some() {
                rendered_keys.push("codex-5h");
                rendered_keys.push("codex-weekly");
                let left = c5
                    .map(|b| {
                        if format_reset(b, now) == "(reset elapsed)" {
                            has_elapsed = true;
                        }
                        format_bucket_inline("5h", b, now, opts)
                    })
                    .unwrap_or_default();
                let right = cw
                    .map(|b| {
                        if format_reset(b, now) == "(reset elapsed)" {
                            has_elapsed = true;
                        }
                        format_bucket_inline("Weekly", b, now, opts)
                    })
                    .unwrap_or_default();
                let grp = paint(&format!("{:<9}", "Codex"), BOLD, opts);
                let _ = writeln!(out, "      {grp} {left}  {right}");
            }

            // Optional Codex Code Review bucket
            if let Some(cr) = snapshot.buckets.get("codex-review") {
                rendered_keys.push("codex-review");
                if format_reset(cr, now) == "(reset elapsed)" {
                    has_elapsed = true;
                }
                let grp = paint(&format!("{:<9}", "Review"), BOLD, opts);
                let line = format_bucket_inline("Weekly", cr, now, opts);
                let _ = writeln!(out, "      {grp} {line}");
            }

            // Any extra / future buckets
            for (key, bucket) in &snapshot.buckets {
                if rendered_keys.contains(&key.as_str()) {
                    continue;
                }
                if format_reset(bucket, now) == "(reset elapsed)" {
                    has_elapsed = true;
                }
                let grp = paint(&format!("{key:<18}"), BOLD, opts);
                let line = format_bucket_inline("", bucket, now, opts);
                let _ = writeln!(out, "      {grp} {line}");
            }

            // Codex reset credits summary if available
            if let Some(rc) = &snapshot.reset_credits {
                let avail_cards: Vec<&crate::store::ResetCreditCard> = rc
                    .cards
                    .iter()
                    .filter(|c| c.status.eq_ignore_ascii_case("available"))
                    .collect();
                let count = rc
                    .available_count
                    .unwrap_or(avail_cards.len() as i64);
                if count > 0 {
                    let next_exp = avail_cards
                        .iter()
                        .filter_map(|c| c.expires_at)
                        .min()
                        .map(|dt| {
                            let local: DateTime<Local> = dt.with_timezone(&Local);
                            format!(" (next expires {})", local.format("%b %d"))
                        })
                        .unwrap_or_default();
                    let plural = if count == 1 { "credit" } else { "credits" };
                    let lbl = paint(&format!("{:<9}", "Reset"), BOLD, opts);
                    let val = paint(&format!("{count} {plural} available{next_exp}"), CYAN, opts);
                    let _ = writeln!(out, "      {lbl} {val}");
                }
            }

            let age = format_age(snapshot.fetched_at, now);
            let mut footer = format!("Updated  {age}");
            if has_elapsed {
                footer.push_str(" · reset elapsed (run 'agent-auth refresh')");
            }
            let _ = writeln!(out, "      {}", paint(&footer, DIM, opts));
        }
    }

    out
}

pub struct ProviderListView<'a> {
    pub provider_title: &'a str,
    pub provider_cmd: &'a str,
    pub accounts: &'a [AccountRecord],
    pub active_id: Option<&'a str>,
    pub unsaved_active_email: Option<&'a str>,
    pub show_tip: bool,
}

pub fn render_provider_list(
    view: &ProviderListView<'_>,
    now: DateTime<Utc>,
    opts: RenderOptions,
) -> String {
    let mut out = String::new();
    out.push_str(&render_section_header(view.provider_title, view.accounts.len(), opts));
    out.push('\n');

    if let Some(email) = view.unsaved_active_email {
        let banner = format!(
            "  Active session ({email}) is not saved yet. Run 'agent-auth {} save' to add it.",
            view.provider_cmd
        );
        let _ = writeln!(out, "{}\n", paint(&banner, YELLOW, opts));
    }

    if view.accounts.is_empty() {
        let _ = writeln!(
            out,
            "  No saved accounts yet. Run 'agent-auth {} save' or 'agent-auth {} login'.\n",
            view.provider_cmd, view.provider_cmd
        );
        return out;
    }

    for (i, acc) in view.accounts.iter().enumerate() {
        let is_active = view.active_id == Some(acc.id.as_str());
        out.push_str(&render_account_card(i + 1, acc, is_active, now, opts));
        out.push('\n');
    }

    if view.show_tip {
        let tip = format!(
            "Tip: 'agent-auth {} switch' to pick interactively · 'agent-auth {} next' to rotate",
            view.provider_cmd, view.provider_cmd
        );
        let _ = writeln!(out, "{}", paint(&tip, DIM, opts));
    }
    out
}

pub fn render_account_list(
    accounts: &[AccountRecord],
    active_id: Option<&str>,
    unsaved_active_email: Option<&str>,
    now: DateTime<Utc>,
    opts: RenderOptions,
) -> String {
    render_provider_list(
        &ProviderListView {
            provider_title: "Antigravity (agy)",
            provider_cmd: "agy",
            accounts,
            active_id,
            unsaved_active_email,
            show_tip: true,
        },
        now,
        opts,
    )
}

pub fn render_picker_item(index_1based: usize, acc: &AccountRecord, is_active: bool) -> String {
    let dot = if is_active { "●" } else { " " };
    let alias = acc.alias.as_deref().unwrap_or("-");
    let plan = short_plan(acc);
    let is_codex = acc
        .quota
        .as_ref()
        .map(|q| q.buckets.contains_key("codex-5h") || q.buckets.contains_key("codex-weekly"))
        .unwrap_or(false)
        || acc.auth_method.as_deref() == Some("chatgpt");

    if is_codex {
        let c5 = compact_pct(acc, "codex-5h");
        let cw = compact_pct(acc, "codex-weekly");
        let resets = acc
            .quota
            .as_ref()
            .and_then(|q| q.reset_credits.as_ref())
            .and_then(|rc| rc.available_count)
            .map(|n| format!(" │ Resets:{n}"))
            .unwrap_or_default();
        format!(
            "{index_1based:02} {dot} {alias:<10} {:<26} {plan:<12} │ 5h:{c5} W:{cw}{resets}",
            acc.email
        )
    } else {
        let g5 = compact_pct(acc, "gemini-5h");
        let gw = compact_pct(acc, "gemini-weekly");
        let t5 = compact_pct(acc, "3p-5h");
        let tw = compact_pct(acc, "3p-weekly");
        format!(
            "{index_1based:02} {dot} {alias:<10} {:<26} {plan:<10} │ Gem 5h:{g5} W:{gw} │ 3P 5h:{t5} W:{tw}",
            acc.email
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::QuotaSnapshot;
    use chrono::Duration;
    use std::collections::BTreeMap;

    fn dt(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn full_account(now: DateTime<Utc>) -> AccountRecord {
        let mut buckets = BTreeMap::new();
        buckets.insert(
            "gemini-5h".into(),
            QuotaBucket {
                remaining_fraction: Some(0.9059),
                remaining_amount: None,
                reset_time: Some(now + Duration::minutes(158)),
                reset_in_seconds: Some(158 * 60),
                disabled: false,
            },
        );
        buckets.insert(
            "gemini-weekly".into(),
            QuotaBucket {
                remaining_fraction: Some(0.8787),
                remaining_amount: None,
                reset_time: Some(now + Duration::days(6)),
                reset_in_seconds: Some(6 * 86400),
                disabled: false,
            },
        );
        buckets.insert(
            "3p-5h".into(),
            QuotaBucket {
                remaining_fraction: Some(1.0),
                remaining_amount: None,
                reset_time: Some(dt("1970-01-01T00:00:00Z")),
                reset_in_seconds: Some(0),
                disabled: false,
            },
        );
        buckets.insert(
            "3p-weekly".into(),
            QuotaBucket {
                remaining_fraction: Some(1.0),
                remaining_amount: None,
                reset_time: Some(dt("1970-01-01T00:00:00Z")),
                reset_in_seconds: Some(0),
                disabled: false,
            },
        );
        buckets.insert(
            "experimental-daily".into(),
            QuotaBucket {
                remaining_fraction: Some(0.5),
                remaining_amount: None,
                reset_time: Some(now + Duration::hours(3)),
                reset_in_seconds: Some(10800),
                disabled: false,
            },
        );

        AccountRecord {
            id: "alice@gmail.com::oauth".into(),
            email: "alice@gmail.com".into(),
            alias: Some("personal".into()),
            auth_method: Some("oauth".into()),
            plan_tier: Some("Google AI Pro".into()),
            account_name: None,
            quota: Some(QuotaSnapshot {
                fetched_at: now,
                buckets,
                reset_credits: None,
            }),
            saved_at: now,
            last_used_at: Some(now),
        }
    }

    #[test]
    fn test_progress_bar_boundaries() {
        assert_eq!(render_progress_bar(0.0, 10), "░░░░░░░░░░");
        assert_eq!(render_progress_bar(1.0, 10), "██████████");
        assert_eq!(render_progress_bar(0.9059, 10), "█████████░");
        assert_eq!(render_progress_bar(-0.5, 10), "░░░░░░░░░░");
        assert_eq!(render_progress_bar(1.5, 10), "██████████");
    }

    #[test]
    fn test_format_reset_edge_cases() {
        let now = dt("2026-12-01T14:00:00Z");

        let ready = QuotaBucket {
            remaining_fraction: Some(1.0),
            remaining_amount: None,
            reset_time: Some(dt("1970-01-01T00:00:00Z")),
            reset_in_seconds: Some(0),
            disabled: false,
        };
        assert_eq!(format_reset(&ready, now), "(ready)");

        let soon = QuotaBucket {
            remaining_fraction: Some(0.91),
            remaining_amount: None,
            reset_time: Some(now + Duration::minutes(158)),
            reset_in_seconds: Some(158 * 60),
            disabled: false,
        };
        assert_eq!(format_reset(&soon, now), "(resets in 2h 38m)");

        let weekly = QuotaBucket {
            remaining_fraction: Some(0.88),
            remaining_amount: None,
            reset_time: Some(now + Duration::days(6)),
            reset_in_seconds: Some(6 * 86400),
            disabled: false,
        };
        let weekly_str = format_reset(&weekly, now);
        assert!(weekly_str.starts_with('(') && weekly_str.ends_with(')'));
        assert!(!weekly_str.contains('-'));

        let elapsed = QuotaBucket {
            remaining_fraction: Some(0.0),
            remaining_amount: None,
            reset_time: Some(now - Duration::minutes(10)),
            reset_in_seconds: Some(600),
            disabled: false,
        };
        assert_eq!(format_reset(&elapsed, now), "(reset elapsed)");

        let disabled = QuotaBucket {
            remaining_fraction: Some(0.0),
            remaining_amount: None,
            reset_time: None,
            reset_in_seconds: None,
            disabled: true,
        };
        assert_eq!(format_reset(&disabled, now), "disabled");
    }

    #[test]
    fn test_render_account_card_includes_known_and_extra_buckets() {
        let now = dt("2026-12-01T14:00:00Z");
        let acc = full_account(now);
        let card = render_account_card(1, &acc, true, now, RenderOptions { color: false });
        assert!(card.contains("01"));
        assert!(card.contains("●"));
        assert!(card.contains("personal"));
        assert!(card.contains("alice@gmail.com"));
        assert!(card.contains("Google AI Pro"));
        assert!(card.contains("[active]"));
        assert!(card.contains("Gemini"));
        assert!(card.contains("3P/Other"));
        assert!(card.contains("experimental-daily"));
        assert!(card.contains("Updated"));
    }

    #[test]
    fn test_render_list_shows_unsaved_active_banner_and_no_ansi_when_color_false() {
        let now = dt("2026-12-01T14:00:00Z");
        let acc = full_account(now);
        let out = render_account_list(
            &[acc],
            None,
            Some("unsaved@gmail.com"),
            now,
            RenderOptions { color: false },
        );
        assert!(!out.contains("\x1b["), "must not contain ANSI codes when color=false");
        assert!(out.contains("unsaved@gmail.com"));
        assert!(out.contains("agent-auth agy save"));
    }

    #[test]
    fn test_render_unsaved_card_uses_dash_row_not_zero() {
        let now = dt("2026-12-01T14:00:00Z");
        let acc = full_account(now);
        let card = render_account_card(0, &acc, true, now, RenderOptions { color: false });
        assert!(card.starts_with("  --  ●"));
    }

    #[test]
    fn test_render_picker_item_compact_summary() {
        let now = dt("2026-12-01T14:00:00Z");
        let acc = full_account(now);
        let line = render_picker_item(1, &acc, true);
        assert!(!line.contains('\n'));
        assert!(line.contains("01"));
        assert!(line.contains("●"));
        assert!(line.contains("personal"));
        assert!(line.contains("alice@gmail.com"));
        assert!(line.contains("Gem 5h:"));
        assert!(line.contains("3P 5h:"));
    }
}
