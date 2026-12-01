use crate::store::{AccountRecord, QuotaBucket};
use chrono::{DateTime, Local, Utc};
use dialoguer::console::measure_text_width;
use std::fmt::Write;

#[derive(Debug, Clone, Copy)]
pub struct RenderOptions {
    pub color: bool,
}

const CARD_WIDTH: usize = 84;
const INNER_WIDTH: usize = CARD_WIDTH - 4; // "│ " + content + " │"
const BAR_WIDTH: usize = 22;

const RESET: &str = "\x1b[0m";
const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const GRAY: &str = "\x1b[90m";
const RED: &str = "\x1b[31m";
const BOLD_RED: &str = "\x1b[1;31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const MAGENTA: &str = "\x1b[35m";
const BOLD_GREEN: &str = "\x1b[1;32m";
const BOLD_YELLOW: &str = "\x1b[1;33m";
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

fn pct_text_color(fraction: f64) -> &'static str {
    if fraction >= 0.50 {
        GREEN
    } else if fraction >= 0.20 {
        YELLOW
    } else {
        BOLD_RED
    }
}

pub fn render_progress_bar(fraction: f64, width: usize) -> String {
    let clamped = fraction.clamp(0.0, 1.0);
    let filled = (clamped * width as f64).round() as usize;
    let empty = width.saturating_sub(filled);
    let mut s = String::with_capacity(width * 3);
    for _ in 0..filled {
        s.push('━');
    }
    for _ in 0..empty {
        s.push('─');
    }
    s
}

fn render_colored_bar(fraction: f64, width: usize, opts: RenderOptions) -> String {
    let clamped = fraction.clamp(0.0, 1.0);
    let filled = (clamped * width as f64).round() as usize;
    let empty = width.saturating_sub(filled);
    let filled_str = "━".repeat(filled);
    let empty_str = "─".repeat(empty);
    if !opts.color {
        return format!("{filled_str}{empty_str}");
    }
    let color = pct_color(clamped);
    let mut out = String::new();
    if filled > 0 {
        out.push_str(&format!("{color}{filled_str}{RESET}"));
    }
    if empty > 0 {
        out.push_str(&format!("{GRAY}{empty_str}{RESET}"));
    }
    out
}

fn truncate_to_width(s: &str, max_width: usize) -> String {
    if measure_text_width(s) <= max_width {
        return s.to_owned();
    }
    if max_width == 0 {
        return String::new();
    }
    if max_width == 1 {
        return "…".to_owned();
    }
    let target = max_width - 1;
    let mut out = String::new();
    let mut w = 0usize;
    for ch in s.chars() {
        let mut buf = [0u8; 4];
        let cw = measure_text_width(ch.encode_utf8(&mut buf));
        if w + cw > target {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

fn box_top(opts: RenderOptions) -> String {
    let line = format!("╭{}╮", "─".repeat(CARD_WIDTH - 2));
    paint(&line, GRAY, opts)
}

fn box_mid(opts: RenderOptions) -> String {
    let line = format!("├{}┤", "─".repeat(CARD_WIDTH - 2));
    paint(&line, GRAY, opts)
}

fn box_bot(opts: RenderOptions) -> String {
    let line = format!("╰{}╯", "─".repeat(CARD_WIDTH - 2));
    paint(&line, GRAY, opts)
}

fn box_row(content: &str, opts: RenderOptions) -> String {
    let w = measure_text_width(content);
    let pad = INNER_WIDTH.saturating_sub(w);
    let border = paint("│", GRAY, opts);
    format!("{border} {content}{} {border}", " ".repeat(pad))
}

fn box_empty_row(opts: RenderOptions) -> String {
    box_row("", opts)
}

fn box_split_row(left: &str, right: &str, opts: RenderOptions) -> String {
    let lw = measure_text_width(left);
    let rw = measure_text_width(right);
    if rw == 0 {
        return box_row(left, opts);
    }
    let gap = INNER_WIDTH.saturating_sub(lw + rw).max(1);
    let content = format!("{left}{}{right}", " ".repeat(gap));
    box_row(&content, opts)
}

pub fn format_reset(bucket: &QuotaBucket, now: DateTime<Utc>) -> String {
    if bucket.disabled {
        return "disabled".into();
    }
    let Some(reset_time) = bucket.reset_time else {
        return match bucket.reset_in_seconds {
            Some(0) => "(ready)".into(),
            Some(secs) if secs > 0 => format!("↻ {}", format_duration_short(secs)),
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

    let rel = format_duration_short(delta);
    let local: DateTime<Local> = reset_time.with_timezone(&Local);
    format!("↻ {rel:<7} · {}", local.format("%d/%m %H:%M"))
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

fn format_bucket_row(
    label: &str,
    bucket: &QuotaBucket,
    now: DateTime<Utc>,
    opts: RenderOptions,
    has_elapsed: &mut bool,
) -> String {
    let lbl = paint(&format!("  {label:<8}"), DIM, opts);

    if bucket.disabled {
        let left = format!("{lbl}{}", paint("disabled", RED, opts));
        return box_row(&left, opts);
    }

    let reset_raw = format_reset(bucket, now);
    if reset_raw == "(reset elapsed)" {
        *has_elapsed = true;
    }

    let reset_styled = match reset_raw.as_str() {
        "" | "(ready)" => String::new(),
        "(reset elapsed)" => paint("↻ reset elapsed", CYAN, opts),
        s => paint(s, GRAY, opts),
    };

    let left = if let Some(frac) = bucket.remaining_fraction {
        let clamped = frac.clamp(0.0, 1.0);
        let pct = clamped * 100.0;
        let bar = render_colored_bar(clamped, BAR_WIDTH, opts);
        let pct_str = paint(&format!("{pct:>5.1}% left"), pct_text_color(clamped), opts);
        format!("{lbl}{bar}  {pct_str}")
    } else if let Some(amt) = bucket.remaining_amount {
        let val = paint(&format!("{amt:.0} left"), GREEN, opts);
        format!("{lbl}{val}")
    } else {
        format!("{lbl}{}", paint("n/a", DIM, opts))
    };

    box_split_row(&left, &reset_styled, opts)
}

fn format_plan_badge(acc: &AccountRecord) -> Option<String> {
    let base = acc
        .plan_tier
        .as_deref()
        .or(acc.auth_method.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let base = match base {
        Some("apikey") => Some("API Key"),
        other => other,
    };
    let ws = acc
        .account_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (base, ws) {
        (Some(b), Some(w)) => Some(format!("[{b} · {w}]")),
        (Some(b), None) => Some(format!("[{b}]")),
        (None, Some(w)) => Some(format!("[{w}]")),
        (None, None) => None,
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
        None => match acc.auth_method.as_deref() {
            Some("apikey") => "API Key".into(),
            _ => "-".into(),
        },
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

pub fn render_section_header(
    title: &str,
    count: usize,
    now: DateTime<Utc>,
    opts: RenderOptions,
) -> String {
    let star = paint("✦", BOLD_CYAN, opts);
    let title_styled = paint(title, BOLD, opts);
    let app_tag = paint(" · agent-auth", DIM, opts);
    let left = format!("{star} {title_styled}{app_tag}");

    let plural = if count == 1 { "account" } else { "accounts" };
    let local: DateTime<Local> = now.with_timezone(&Local);
    let right_raw = format!("{count} {plural} · {}", local.format("%H:%M:%S · %d/%m/%Y"));
    let right = paint(&right_raw, DIM, opts);

    let lw = measure_text_width(&left);
    let rw = measure_text_width(&right);
    let gap = CARD_WIDTH.saturating_sub(lw + rw).max(2);
    format!("{left}{}{right}\n", " ".repeat(gap))
}

fn render_card_header_row(
    index_1based: usize,
    acc: &AccountRecord,
    is_active: bool,
    opts: RenderOptions,
) -> String {
    let idx_raw = if index_1based == 0 {
        "--".to_owned()
    } else {
        format!("#{index_1based:02}")
    };

    let mut right_parts: Vec<String> = Vec::new();
    if let Some(badge) = format_plan_badge(acc) {
        right_parts.push(paint(&badge, MAGENTA, opts));
    }
    if is_active {
        right_parts.push(paint("★ active", BOLD_YELLOW, opts));
    }
    right_parts.push(paint(&idx_raw, GRAY, opts));
    let right = right_parts.join("  ");
    let rw = measure_text_width(&right);

    let dot = if is_active {
        paint("●", BOLD_GREEN, opts)
    } else {
        paint("○", GRAY, opts)
    };

    // Reserve at least 2 spaces between left identity and right metadata
    let max_left_text = INNER_WIDTH.saturating_sub(rw + 2 + 2); // 2 for "● " + 2 gap
    let left = if let Some(alias) = acc.alias.as_deref().filter(|s| !s.trim().is_empty()) {
        let alias_w = measure_text_width(alias);
        let email_budget = max_left_text.saturating_sub(alias_w + 2);
        if email_budget >= 6 {
            let email_disp = truncate_to_width(&acc.email, email_budget);
            let alias_styled = paint(alias, BOLD_CYAN, opts);
            let email_styled = if is_active {
                paint(&email_disp, BOLD, opts)
            } else {
                paint(&email_disp, DIM, opts)
            };
            format!("{dot} {alias_styled}  {email_styled}")
        } else {
            let combined = truncate_to_width(&format!("{alias}  {}", acc.email), max_left_text);
            format!("{dot} {}", paint(&combined, BOLD_CYAN, opts))
        }
    } else {
        let email_disp = truncate_to_width(&acc.email, max_left_text);
        let email_styled = if is_active {
            paint(&email_disp, BOLD, opts)
        } else {
            email_disp
        };
        format!("{dot} {email_styled}")
    };

    box_split_row(&left, &right, opts)
}

pub fn render_account_card(
    index_1based: usize,
    acc: &AccountRecord,
    is_active: bool,
    now: DateTime<Utc>,
    opts: RenderOptions,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{}", box_top(opts));
    let _ = writeln!(out, "{}", render_card_header_row(index_1based, acc, is_active, opts));
    let _ = writeln!(out, "{}", box_mid(opts));

    match &acc.quota {
        None => {
            if acc.auth_method.as_deref() == Some("apikey") {
                let _ = writeln!(out, "{}", box_row(&paint("API Key", BOLD, opts), opts));
                let _ = writeln!(
                    out,
                    "{}",
                    box_row(
                        &paint("  Metered API key billing (no subscription quota)", DIM, opts),
                        opts
                    )
                );
            } else {
                let _ = writeln!(
                    out,
                    "{}",
                    box_row(
                        &paint("  Quota not fetched yet — run 'agent-auth refresh'", DIM, opts),
                        opts
                    )
                );
            }
        }
        Some(snapshot) => {
            let mut rendered_keys: Vec<&str> = Vec::new();
            let mut has_elapsed = false;
            let mut group_count = 0usize;
            let updated_tag = paint(&format!("updated {}", format_age(snapshot.fetched_at, now)), GRAY, opts);

            let mut write_group_header = |out: &mut String, title: &str| {
                if group_count > 0 {
                    let _ = writeln!(out, "{}", box_empty_row(opts));
                }
                let title_styled = paint(title, BOLD, opts);
                if group_count == 0 {
                    let _ = writeln!(out, "{}", box_split_row(&title_styled, &updated_tag, opts));
                } else {
                    let _ = writeln!(out, "{}", box_row(&title_styled, opts));
                }
                group_count += 1;
            };

            // Group 1: Gemini Models (Antigravity)
            let g5 = snapshot.buckets.get("gemini-5h");
            let gw = snapshot.buckets.get("gemini-weekly");
            if g5.is_some() || gw.is_some() {
                rendered_keys.push("gemini-5h");
                rendered_keys.push("gemini-weekly");
                write_group_header(&mut out, "Gemini Models");
                if let Some(b) = g5 {
                    let _ = writeln!(
                        out,
                        "{}",
                        format_bucket_row("5-hour", b, now, opts, &mut has_elapsed)
                    );
                }
                if let Some(b) = gw {
                    let _ = writeln!(
                        out,
                        "{}",
                        format_bucket_row("Weekly", b, now, opts, &mut has_elapsed)
                    );
                }
            }

            // Group 2: Claude & GPT Models (Antigravity 3P)
            let t5 = snapshot.buckets.get("3p-5h");
            let tw = snapshot.buckets.get("3p-weekly");
            if t5.is_some() || tw.is_some() {
                rendered_keys.push("3p-5h");
                rendered_keys.push("3p-weekly");
                write_group_header(&mut out, "Claude & GPT Models");
                if let Some(b) = t5 {
                    let _ = writeln!(
                        out,
                        "{}",
                        format_bucket_row("5-hour", b, now, opts, &mut has_elapsed)
                    );
                }
                if let Some(b) = tw {
                    let _ = writeln!(
                        out,
                        "{}",
                        format_bucket_row("Weekly", b, now, opts, &mut has_elapsed)
                    );
                }
            }

            // Group 3: Codex Usage (5-hour, Weekly, optional Review)
            let c5 = snapshot.buckets.get("codex-5h");
            let cw = snapshot.buckets.get("codex-weekly");
            let cr = snapshot.buckets.get("codex-review");
            if c5.is_some() || cw.is_some() || cr.is_some() {
                rendered_keys.push("codex-5h");
                rendered_keys.push("codex-weekly");
                rendered_keys.push("codex-review");
                write_group_header(&mut out, "Codex Usage");
                if let Some(b) = c5 {
                    let _ = writeln!(
                        out,
                        "{}",
                        format_bucket_row("5-hour", b, now, opts, &mut has_elapsed)
                    );
                }
                if let Some(b) = cw {
                    let _ = writeln!(
                        out,
                        "{}",
                        format_bucket_row("Weekly", b, now, opts, &mut has_elapsed)
                    );
                }
                if let Some(b) = cr {
                    let _ = writeln!(
                        out,
                        "{}",
                        format_bucket_row("Review", b, now, opts, &mut has_elapsed)
                    );
                }
            }

            // Any extra / future buckets
            let extra: Vec<(&String, &QuotaBucket)> = snapshot
                .buckets
                .iter()
                .filter(|(k, _)| !rendered_keys.contains(&k.as_str()))
                .collect();
            if !extra.is_empty() {
                write_group_header(&mut out, "Other Quotas");
                for (key, bucket) in extra {
                    let short_lbl = truncate_to_width(key, 8);
                    let _ = writeln!(
                        out,
                        "{}",
                        format_bucket_row(&short_lbl, bucket, now, opts, &mut has_elapsed)
                    );
                }
            }

            // Codex reset credits summary if available
            if let Some(rc) = &snapshot.reset_credits {
                let avail_cards: Vec<&crate::store::ResetCreditCard> = rc
                    .cards
                    .iter()
                    .filter(|c| c.status.eq_ignore_ascii_case("available"))
                    .collect();
                let count = rc.available_count.unwrap_or(avail_cards.len() as i64);
                if count > 0 {
                    if group_count > 0 {
                        let _ = writeln!(out, "{}", box_empty_row(opts));
                    }
                    let plural = if count == 1 { "credit" } else { "credits" };
                    let left = format!(
                        "{}  {}",
                        paint("Reset Credits", BOLD, opts),
                        paint(&format!("✦ {count} {plural} available"), CYAN, opts)
                    );
                    let right = avail_cards
                        .iter()
                        .filter_map(|c| c.expires_at)
                        .min()
                        .map(|dt| {
                            let local: DateTime<Local> = dt.with_timezone(&Local);
                            paint(&format!("expires {}", local.format("%d/%m/%Y")), GRAY, opts)
                        })
                        .unwrap_or_default();
                    let _ = writeln!(out, "{}", box_split_row(&left, &right, opts));
                    group_count += 1;
                }
            }

            if group_count == 0 {
                let _ = writeln!(
                    out,
                    "{}",
                    box_split_row(
                        &paint("  No quota buckets reported", DIM, opts),
                        &updated_tag,
                        opts
                    )
                );
            }

            if has_elapsed {
                let _ = writeln!(out, "{}", box_empty_row(opts));
                let _ = writeln!(
                    out,
                    "{}",
                    box_row(
                        &paint(
                            "  ↻ Quota window elapsed — run 'agent-auth refresh' to update",
                            CYAN,
                            opts
                        ),
                        opts
                    )
                );
            }
        }
    }

    let _ = writeln!(out, "{}", box_bot(opts));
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
    out.push_str(&render_section_header(
        view.provider_title,
        view.accounts.len(),
        now,
        opts,
    ));

    if let Some(email) = view.unsaved_active_email {
        let banner = format!(
            "  ⚠ Active session ({email}) is not saved yet — run 'agent-auth {} save'",
            view.provider_cmd
        );
        let _ = writeln!(out, "{}", paint(&banner, YELLOW, opts));
    }

    if view.accounts.is_empty() {
        let _ = writeln!(
            out,
            "{}",
            box_top(opts)
        );
        let _ = writeln!(
            out,
            "{}",
            box_row(
                &paint(
                    &format!(
                        "No saved accounts yet. Run 'agent-auth {} save' or 'agent-auth {} login'.",
                        view.provider_cmd, view.provider_cmd
                    ),
                    DIM,
                    opts
                ),
                opts
            )
        );
        let _ = writeln!(out, "{}", box_bot(opts));
        return out;
    }

    for (i, acc) in view.accounts.iter().enumerate() {
        let is_active = view.active_id == Some(acc.id.as_str());
        out.push_str(&render_account_card(i + 1, acc, is_active, now, opts));
    }

    if view.show_tip {
        let tip = format!(
            "Tip: 'agent-auth {} switch' · 'agent-auth {} next' · 'agent-auth {} refresh'",
            view.provider_cmd, view.provider_cmd, view.provider_cmd
        );
        let _ = writeln!(out, "\n{}", paint(&tip, DIM, opts));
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
            provider_title: "Antigravity Quota",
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
    let dot = if is_active { "●" } else { "○" };
    let identity = match acc.alias.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(al) => format!("{al} ({})", acc.email),
        None => acc.email.clone(),
    };
    let identity_disp = truncate_to_width(&identity, 34);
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
            .filter(|&n| n > 0)
            .map(|n| format!(" │ ✦{n}"))
            .unwrap_or_default();
        format!(
            "#{index_1based:02} {dot} {identity_disp:<34} [{plan:<12}] │ 5h:{c5}  W:{cw}{resets}"
        )
    } else {
        let g5 = compact_pct(acc, "gemini-5h");
        let gw = compact_pct(acc, "gemini-weekly");
        let t5 = compact_pct(acc, "3p-5h");
        let tw = compact_pct(acc, "3p-weekly");
        format!(
            "#{index_1based:02} {dot} {identity_disp:<34} [{plan:<10}] │ Gem 5h:{g5} W:{gw} │ 3P 5h:{t5} W:{tw}"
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
        assert_eq!(render_progress_bar(0.0, 10), "──────────");
        assert_eq!(render_progress_bar(1.0, 10), "━━━━━━━━━━");
        assert_eq!(render_progress_bar(0.9059, 10), "━━━━━━━━━─");
        assert_eq!(render_progress_bar(-0.5, 10), "──────────");
        assert_eq!(render_progress_bar(1.5, 10), "━━━━━━━━━━");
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
        let soon_str = format_reset(&soon, now);
        assert!(soon_str.starts_with("↻ 2h 38m"));
        assert!(soon_str.contains("·"));

        let weekly = QuotaBucket {
            remaining_fraction: Some(0.88),
            remaining_amount: None,
            reset_time: Some(now + Duration::days(6)),
            reset_in_seconds: Some(6 * 86400),
            disabled: false,
        };
        let weekly_str = format_reset(&weekly, now);
        assert!(weekly_str.starts_with("↻ 6d 0h"));
        assert!(weekly_str.contains("·"));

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
    fn test_render_account_card_has_exact_box_alignment() {
        let now = dt("2026-12-01T14:00:00Z");
        let acc = full_account(now);
        for color in [false, true] {
            let card = render_account_card(1, &acc, true, now, RenderOptions { color });
            for line in card.lines() {
                assert_eq!(
                    measure_text_width(line),
                    CARD_WIDTH,
                    "misaligned box line (color={color}): {line:?}"
                );
            }
        }
        let plain = render_account_card(1, &acc, true, now, RenderOptions { color: false });
        assert!(plain.contains("#01"));
        assert!(plain.contains("●"));
        assert!(plain.contains("personal"));
        assert!(plain.contains("alice@gmail.com"));
        assert!(plain.contains("[Google AI Pro]"));
        assert!(plain.contains("★ active"));
        assert!(plain.contains("Gemini Models"));
        assert!(plain.contains("Claude & GPT Models"));
        assert!(plain.contains("Other Quotas"));
        assert!(plain.contains("90.6% left"));
        assert!(plain.contains("updated just now"));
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
        assert!(card.contains("-- │"));
        assert!(!card.contains("#00"));
    }

    #[test]
    fn test_render_picker_item_compact_summary() {
        let now = dt("2026-12-01T14:00:00Z");
        let acc = full_account(now);
        let line = render_picker_item(1, &acc, true);
        assert!(!line.contains('\n'));
        assert!(line.contains("#01"));
        assert!(line.contains("●"));
        assert!(line.contains("personal"));
        assert!(line.contains("alice@gmail.com"));
        assert!(line.contains("Gem 5h:"));
        assert!(line.contains("3P 5h:"));
    }
}
