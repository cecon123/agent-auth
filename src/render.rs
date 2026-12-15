use crate::store::{AccountRecord, QuotaBucket};
use chrono::{DateTime, Local, Utc};
use dialoguer::console::{Key, Term, measure_text_width};
use std::fmt::Write;
use std::io::{self, IsTerminal, Write as IoWrite};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration as StdDuration, Instant};

pub struct Spinner {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Spinner {
    pub fn start(message: impl Into<String>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        if !io::stderr().is_terminal() {
            return Self { stop, handle: None };
        }
        let color = std::env::var_os("NO_COLOR").is_none();
        let msg = message.into();
        let stop_flag = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
            let started = Instant::now();
            let mut idx = 0usize;
            while !stop_flag.load(Ordering::Relaxed) {
                let frame = FRAMES[idx % FRAMES.len()];
                let elapsed = started.elapsed().as_secs_f64();
                let line = if color {
                    format!("\r\x1b[2K{BOLD_CYAN}{frame}{RESET} {msg} {GRAY}{elapsed:.1}s{RESET}")
                } else {
                    format!("\r\x1b[2K{frame} {msg} {elapsed:.1}s")
                };
                let mut err = io::stderr().lock();
                let _ = err.write_all(line.as_bytes()).and_then(|_| err.flush());
                drop(err);
                idx = idx.wrapping_add(1);
                std::thread::sleep(StdDuration::from_millis(80));
            }
            let mut err = io::stderr().lock();
            let _ = err.write_all(b"\r\x1b[2K").and_then(|_| err.flush());
        });
        Self {
            stop,
            handle: Some(handle),
        }
    }

    pub fn stop(mut self) {
        self.finish();
    }

    fn finish(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        self.finish();
    }
}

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

fn wrap_model_list(models: &[String], max_width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for (i, m) in models.iter().enumerate() {
        let token = if i + 1 < models.len() {
            format!("{m},")
        } else {
            m.clone()
        };
        if current.is_empty() {
            current = token;
        } else if measure_text_width(&current) + 1 + measure_text_width(&token) <= max_width {
            current.push(' ');
            current.push_str(&token);
        } else {
            lines.push(current);
            current = token;
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

fn write_group_models(out: &mut String, models: Option<&Vec<String>>, opts: RenderOptions) {
    let Some(list) = models.filter(|m| !m.is_empty()) else {
        return;
    };
    for line in wrap_model_list(list, INNER_WIDTH.saturating_sub(2)) {
        let content = format!("  {}", paint(&line, GRAY, opts));
        let _ = writeln!(out, "{}", box_row(&content, opts));
    }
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
                write_group_models(&mut out, snapshot.group_models.get("gemini"), opts);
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
                write_group_models(&mut out, snapshot.group_models.get("3p"), opts);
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

pub struct PickerState<'a> {
    pub title: &'a str,
    pub accounts: &'a [AccountRecord],
    pub active_id: Option<&'a str>,
    pub cursor: usize,
    pub scroll_offset: usize,
    pub max_visible: usize,
    pub selected: Option<&'a [bool]>,
    pub width: usize,
    pub now: DateTime<Utc>,
    pub opts: RenderOptions,
}

fn is_codex_record(acc: &AccountRecord) -> bool {
    acc.quota
        .as_ref()
        .map(|q| q.buckets.contains_key("codex-5h") || q.buckets.contains_key("codex-weekly"))
        .unwrap_or(false)
        || acc.auth_method.as_deref() == Some("chatgpt")
        || acc.auth_method.as_deref() == Some("apikey")
}

fn colored_compact_pct(acc: &AccountRecord, key: &str, opts: RenderOptions) -> String {
    match acc.quota.as_ref().and_then(|q| q.buckets.get(key)) {
        Some(b) if b.disabled => paint(" dis", RED, opts),
        Some(b) => match b.remaining_fraction {
            Some(f) => {
                let clamped = f.clamp(0.0, 1.0);
                let pct = (clamped * 100.0).round() as u32;
                paint(&format!("{pct:>3}%"), pct_text_color(clamped), opts)
            }
            None => paint("  - ", GRAY, opts),
        },
        None => paint("  - ", GRAY, opts),
    }
}

fn picker_border_with_tag(
    left_corner: char,
    right_corner: char,
    tag: Option<&str>,
    box_w: usize,
    opts: RenderOptions,
) -> String {
    let inner = box_w.saturating_sub(2);
    if let Some(t) = tag.filter(|s| !s.is_empty()) {
        let max_tag = inner.saturating_sub(6);
        if max_tag >= 4 {
            let trimmed = truncate_to_width(t, max_tag);
            let tw = measure_text_width(&trimmed);
            let right_dashes = inner.saturating_sub(tw + 4);
            let line = format!(
                "{left_corner}── {trimmed} {}{right_corner}",
                "─".repeat(right_dashes)
            );
            return paint(&line, GRAY, opts);
        }
    }
    let line = format!("{left_corner}{}{right_corner}", "─".repeat(inner));
    paint(&line, GRAY, opts)
}

fn picker_box_row(content: &str, inner_w: usize, opts: RenderOptions) -> String {
    let w = measure_text_width(content);
    let pad = inner_w.saturating_sub(w);
    let border = paint("│", GRAY, opts);
    format!("{border} {content}{} {border}", " ".repeat(pad))
}

fn picker_box_split(left: &str, right: &str, inner_w: usize, opts: RenderOptions) -> String {
    let lw = measure_text_width(left);
    let rw = measure_text_width(right);
    if rw == 0 {
        return picker_box_row(left, inner_w, opts);
    }
    if lw + rw + 1 > inner_w {
        return picker_box_row(left, inner_w, opts);
    }
    let gap = inner_w - lw - rw;
    picker_box_row(&format!("{left}{}{right}", " ".repeat(gap)), inner_w, opts)
}

fn render_picker_preview(
    acc: &AccountRecord,
    inner_w: usize,
    now: DateTime<Utc>,
    opts: RenderOptions,
) -> String {
    let Some(snapshot) = &acc.quota else {
        if acc.auth_method.as_deref() == Some("apikey") {
            let txt = truncate_to_width("  API Key · metered billing (no subscription quota)", inner_w);
            return paint(&txt, DIM, opts);
        }
        let txt = truncate_to_width("  Quota not fetched yet — run 'agent-auth refresh'", inner_w);
        return paint(&txt, DIM, opts);
    };

    let mut segments: Vec<String> = Vec::new();
    let pairs: &[(&str, &str)] = if is_codex_record(acc) {
        &[("5h", "codex-5h"), ("Weekly", "codex-weekly")]
    } else if snapshot.buckets.contains_key("3p-5h") || snapshot.buckets.contains_key("3p-weekly") {
        &[("Gem 5h", "gemini-5h"), ("Gem W", "gemini-weekly"), ("3P 5h", "3p-5h")]
    } else {
        &[("5h", "gemini-5h"), ("Weekly", "gemini-weekly")]
    };

    let bar_w = if inner_w >= 74 && pairs.len() <= 2 {
        10
    } else if inner_w >= 62 && pairs.len() <= 2 {
        6
    } else {
        0
    };
    let show_reset = inner_w >= 68 && pairs.len() <= 2;

    for &(lbl, key) in pairs {
        let Some(b) = snapshot.buckets.get(key) else {
            continue;
        };
        if b.disabled {
            segments.push(format!("{} {}", paint(lbl, DIM, opts), paint("disabled", RED, opts)));
            continue;
        }
        if let Some(frac) = b.remaining_fraction {
            let clamped = frac.clamp(0.0, 1.0);
            let pct = clamped * 100.0;
            let pct_s = paint(&format!("{pct:>5.1}%"), pct_text_color(clamped), opts);
            let mut seg = if bar_w > 0 {
                let bar = render_colored_bar(clamped, bar_w, opts);
                format!("{} {bar} {pct_s}", paint(lbl, DIM, opts))
            } else {
                format!("{} {pct_s}", paint(lbl, DIM, opts))
            };
            if show_reset {
                if let Some(rt) = b.reset_time {
                    let delta = (rt - now).num_seconds();
                    if delta > 0 {
                        seg.push(' ');
                        seg.push_str(&paint(&format!("↻ {}", format_duration_short(delta)), GRAY, opts));
                    }
                }
            }
            segments.push(seg);
        }
    }

    if segments.is_empty() {
        let txt = truncate_to_width("  No quota details available", inner_w);
        return paint(&txt, DIM, opts);
    }

    let mut line = String::from("  ");
    for (i, seg) in segments.iter().enumerate() {
        let sep = if i == 0 { "" } else { "   " };
        if measure_text_width(&line) + sep.len() + measure_text_width(seg) <= inner_w {
            line.push_str(sep);
            line.push_str(seg);
        }
    }
    line
}

pub fn render_picker_frame(state: &PickerState<'_>) -> Vec<String> {
    let box_w = state.width.clamp(30, CARD_WIDTH);
    let inner_w = box_w.saturating_sub(4);
    let opts = state.opts;
    let total = state.accounts.len();
    let visible_count = state.max_visible.min(total);
    let scroll = state.scroll_offset.min(total.saturating_sub(visible_count));

    let mut lines = Vec::with_capacity(visible_count + 5);

    // 1. Header line (guaranteed <= box_w)
    let left_hdr = format!("{} {}", paint("✦", BOLD_CYAN, opts), paint(state.title, BOLD, opts));
    let left_hdr_w = measure_text_width(&left_hdr);
    let hint_candidates: &[&str] = if state.selected.is_some() {
        &[
            "↑↓ move · space toggle · ↵ confirm · esc",
            "↑↓ · space · ↵ · esc",
            "↑↓ · ↵",
        ]
    } else {
        &[
            "↑↓ move · 1-9 jump · ↵ select · esc",
            "↑↓ · ↵ select · esc",
            "↑↓ · ↵",
        ]
    };
    let chosen_hint = hint_candidates
        .iter()
        .copied()
        .find(|h| left_hdr_w + 2 + measure_text_width(h) <= box_w);
    if let Some(h) = chosen_hint {
        let gap = box_w - left_hdr_w - measure_text_width(h);
        lines.push(format!("{left_hdr}{}{}", " ".repeat(gap), paint(h, GRAY, opts)));
    } else {
        let plain_title = truncate_to_width(&format!("✦ {}", state.title), box_w);
        lines.push(paint(&plain_title, BOLD, opts));
    }

    // 2. Top border (with scroll-up indicator if needed)
    let above_tag = (scroll > 0).then(|| format!("▲ {scroll} above"));
    lines.push(picker_border_with_tag('╭', '╮', above_tag.as_deref(), box_w, opts));

    // 3. Visible account rows
    for (row_offset, acc) in state
        .accounts
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_count)
    {
        let is_focused = row_offset == state.cursor;
        let is_active = state.active_id == Some(acc.id.as_str());
        let pointer = if is_focused {
            paint("❯", BOLD_CYAN, opts)
        } else {
            " ".to_owned()
        };
        let checkbox = match state.selected {
            Some(sel) if sel.get(row_offset).copied().unwrap_or(false) => {
                format!("{} ", paint("[✓]", BOLD_GREEN, opts))
            }
            Some(_) => format!("{} ", paint("[ ]", GRAY, opts)),
            None => String::new(),
        };
        let dot = if is_active {
            paint("●", BOLD_GREEN, opts)
        } else {
            paint("○", GRAY, opts)
        };
        let idx_str = if is_focused {
            paint(&format!("#{:02}", row_offset + 1), BOLD_CYAN, opts)
        } else {
            paint(&format!("#{:02}", row_offset + 1), GRAY, opts)
        };

        // Build right side (quota + optional short plan badge), adapting to box_w
        let quota_right = if acc.auth_method.as_deref() == Some("apikey") && acc.quota.is_none() {
            paint("API Key", DIM, opts)
        } else if is_codex_record(acc) {
            let c5 = colored_compact_pct(acc, "codex-5h", opts);
            let cw = colored_compact_pct(acc, "codex-weekly", opts);
            let rc = acc
                .quota
                .as_ref()
                .and_then(|q| q.reset_credits.as_ref())
                .and_then(|r| r.available_count)
                .filter(|&n| n > 0)
                .map(|n| format!(" {}", paint(&format!("✦{n}"), CYAN, opts)))
                .unwrap_or_default();
            format!(
                "{} {c5}  {} {cw}{rc}",
                paint("5h", GRAY, opts),
                paint("W", GRAY, opts)
            )
        } else {
            let g5 = colored_compact_pct(acc, "gemini-5h", opts);
            let gw = colored_compact_pct(acc, "gemini-weekly", opts);
            let has_3p = acc
                .quota
                .as_ref()
                .map(|q| q.buckets.contains_key("3p-5h") || q.buckets.contains_key("3p-weekly"))
                .unwrap_or(false);
            if has_3p && inner_w >= 64 {
                let t5 = colored_compact_pct(acc, "3p-5h", opts);
                format!(
                    "{} {g5}  {} {t5}",
                    paint("Gem", GRAY, opts),
                    paint("3P", GRAY, opts)
                )
            } else {
                format!(
                    "{} {g5}  {} {gw}",
                    paint("5h", GRAY, opts),
                    paint("W", GRAY, opts)
                )
            }
        };

        let prefix = format!("{pointer} {checkbox}{dot} {idx_str}  ");
        let prefix_w = measure_text_width(&prefix);

        let short_tier = acc
            .plan_tier
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.strip_prefix("Google AI ").unwrap_or(s));
        let candidate_full = if let Some(tier) = short_tier {
            let badge = paint(&format!("[{}]", truncate_to_width(tier, 10)), MAGENTA, opts);
            format!("{badge}  {quota_right}")
        } else {
            quota_right.clone()
        };
        let right = if prefix_w + measure_text_width(&candidate_full) + 10 <= inner_w {
            candidate_full
        } else if prefix_w + measure_text_width(&quota_right) + 10 <= inner_w {
            quota_right
        } else {
            String::new()
        };

        let right_w = measure_text_width(&right);
        let id_budget = inner_w
            .saturating_sub(prefix_w + right_w + if right_w > 0 { 2 } else { 0 });

        let identity_styled = if let Some(al) = acc.alias.as_deref().filter(|s| !s.trim().is_empty()) {
            let al_w = measure_text_width(al);
            let email_budget = id_budget.saturating_sub(al_w + 2);
            if email_budget >= 6 {
                let email_s = truncate_to_width(&acc.email, email_budget);
                let al_c = paint(al, BOLD_CYAN, opts);
                let em_c = if is_focused {
                    paint(&email_s, BOLD, opts)
                } else {
                    paint(&email_s, DIM, opts)
                };
                format!("{al_c}  {em_c}")
            } else {
                let comb = truncate_to_width(&format!("{al}  {}", acc.email), id_budget);
                if is_focused {
                    paint(&comb, BOLD_CYAN, opts)
                } else {
                    comb
                }
            }
        } else {
            let email_s = truncate_to_width(&acc.email, id_budget);
            if is_focused {
                paint(&email_s, BOLD, opts)
            } else if is_active {
                email_s
            } else {
                paint(&email_s, DIM, opts)
            }
        };

        let left = format!("{prefix}{identity_styled}");
        lines.push(picker_box_split(&left, &right, inner_w, opts));
    }

    // 4. Divider (with scroll-down indicator if needed)
    let below = total.saturating_sub(scroll + visible_count);
    let below_tag = (below > 0).then(|| format!("▼ {below} below"));
    lines.push(picker_border_with_tag('├', '┤', below_tag.as_deref(), box_w, opts));

    // 5. Highlighted account live preview row
    let preview = state
        .accounts
        .get(state.cursor)
        .map(|acc| render_picker_preview(acc, inner_w, state.now, opts))
        .unwrap_or_default();
    lines.push(picker_box_row(&preview, inner_w, opts));

    // 6. Bottom border (with highlighted account plan/workspace badge if present)
    let footer_tag = state.accounts.get(state.cursor).and_then(|acc| {
        let mut parts = Vec::new();
        if let Some(badge) = format_plan_badge(acc) {
            parts.push(badge.trim_matches(['[', ']']).to_owned());
        }
        if state.active_id == Some(acc.id.as_str()) {
            parts.push("★ active".into());
        }
        if let Some(q) = &acc.quota {
            parts.push(format!("updated {}", format_age(q.fetched_at, state.now)));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    });
    lines.push(picker_border_with_tag('╰', '╯', footer_tag.as_deref(), box_w, opts));

    lines
}

struct CursorRestoreGuard<'a>(&'a Term);

impl Drop for CursorRestoreGuard<'_> {
    fn drop(&mut self) {
        let _ = self.0.show_cursor();
    }
}

fn draw_picker_frame(term: &Term, lines: &[String], prev_lines: usize) -> Result<usize, String> {
    let mut buf = String::new();
    if prev_lines > 0 {
        let _ = write!(buf, "\r\x1b[{prev_lines}A");
    }
    for line in lines {
        buf.push_str("\x1b[2K");
        buf.push_str(line);
        buf.push_str("\r\n");
    }
    if lines.len() < prev_lines {
        let extra = prev_lines - lines.len();
        for _ in 0..extra {
            buf.push_str("\x1b[2K\r\n");
        }
        let _ = write!(buf, "\x1b[{extra}A");
    }
    let mut handle = term;
    handle
        .write_all(buf.as_bytes())
        .and_then(|_| handle.flush())
        .map_err(|e| format!("Failed to draw interactive picker: {e}"))?;
    Ok(lines.len())
}

fn clear_picker_frame(term: &Term, prev_lines: usize) {
    if prev_lines == 0 {
        return;
    }
    let mut buf = String::new();
    let _ = write!(buf, "\r\x1b[{prev_lines}A");
    for _ in 0..prev_lines {
        buf.push_str("\x1b[2K\r\n");
    }
    let _ = write!(buf, "\r\x1b[{prev_lines}A");
    let mut handle = term;
    let _ = handle.write_all(buf.as_bytes()).and_then(|_| handle.flush());
}

pub fn pick_account_interactive(
    title: &str,
    accounts: &[AccountRecord],
    active_id: Option<&str>,
    now: DateTime<Utc>,
    opts: RenderOptions,
) -> Result<Option<usize>, String> {
    if accounts.is_empty() {
        return Err("No saved accounts available.".into());
    }
    let term = Term::stderr();
    let _ = term.hide_cursor();
    let _cursor_guard = CursorRestoreGuard(&term);

    let mut cursor = active_id
        .and_then(|aid| accounts.iter().position(|a| a.id == aid))
        .unwrap_or(0);
    let mut scroll_offset = 0usize;
    let mut prev_lines = 0usize;

    loop {
        let (rows, cols) = term.size();
        // Strictly < terminal width so NO line can ever autowrap and corrupt lines above
        let width = (cols as usize).saturating_sub(1).clamp(30, CARD_WIDTH);
        let max_visible = accounts.len().min((rows as usize).saturating_sub(7).max(3)).max(1);
        if cursor < scroll_offset {
            scroll_offset = cursor;
        } else if cursor >= scroll_offset + max_visible {
            scroll_offset = cursor + 1 - max_visible;
        }

        let frame = render_picker_frame(&PickerState {
            title,
            accounts,
            active_id,
            cursor,
            scroll_offset,
            max_visible,
            selected: None,
            width,
            now,
            opts,
        });
        prev_lines = draw_picker_frame(&term, &frame, prev_lines)?;

        match term.read_key() {
            Ok(Key::ArrowUp) | Ok(Key::Char('k')) => {
                cursor = if cursor == 0 {
                    accounts.len() - 1
                } else {
                    cursor - 1
                };
            }
            Ok(Key::ArrowDown) | Ok(Key::Char('j')) => {
                cursor = (cursor + 1) % accounts.len();
            }
            Ok(Key::Home) | Ok(Key::Char('g')) => {
                cursor = 0;
            }
            Ok(Key::End) | Ok(Key::Char('G')) => {
                cursor = accounts.len() - 1;
            }
            Ok(Key::Char(ch @ '1'..='9')) => {
                let target = (ch as usize) - ('1' as usize);
                if target < accounts.len() {
                    cursor = target;
                }
            }
            Ok(Key::Enter) => {
                clear_picker_frame(&term, prev_lines);
                return Ok(Some(cursor));
            }
            Ok(Key::Escape) | Ok(Key::Char('q')) => {
                clear_picker_frame(&term, prev_lines);
                return Ok(None);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                clear_picker_frame(&term, prev_lines);
                return Ok(None);
            }
            Err(e) => {
                clear_picker_frame(&term, prev_lines);
                return Err(format!("Interactive selection failed: {e}"));
            }
            _ => {}
        }
    }
}

pub fn pick_accounts_multi_interactive(
    title: &str,
    accounts: &[AccountRecord],
    active_id: Option<&str>,
    now: DateTime<Utc>,
    opts: RenderOptions,
) -> Result<Option<Vec<usize>>, String> {
    if accounts.is_empty() {
        return Err("No saved accounts available.".into());
    }
    let term = Term::stderr();
    let _ = term.hide_cursor();
    let _cursor_guard = CursorRestoreGuard(&term);

    let mut cursor = 0usize;
    let mut scroll_offset = 0usize;
    let mut selected = vec![false; accounts.len()];
    let mut prev_lines = 0usize;

    loop {
        let (rows, cols) = term.size();
        let width = (cols as usize).saturating_sub(1).clamp(30, CARD_WIDTH);
        let max_visible = accounts.len().min((rows as usize).saturating_sub(7).max(3)).max(1);
        if cursor < scroll_offset {
            scroll_offset = cursor;
        } else if cursor >= scroll_offset + max_visible {
            scroll_offset = cursor + 1 - max_visible;
        }

        let frame = render_picker_frame(&PickerState {
            title,
            accounts,
            active_id,
            cursor,
            scroll_offset,
            max_visible,
            selected: Some(&selected),
            width,
            now,
            opts,
        });
        prev_lines = draw_picker_frame(&term, &frame, prev_lines)?;

        match term.read_key() {
            Ok(Key::ArrowUp) | Ok(Key::Char('k')) => {
                cursor = if cursor == 0 {
                    accounts.len() - 1
                } else {
                    cursor - 1
                };
            }
            Ok(Key::ArrowDown) | Ok(Key::Char('j')) => {
                cursor = (cursor + 1) % accounts.len();
            }
            Ok(Key::Char(' ')) => {
                selected[cursor] = !selected[cursor];
            }
            Ok(Key::Char('a')) => {
                let all_checked = selected.iter().all(|&b| b);
                selected.fill(!all_checked);
            }
            Ok(Key::Char(ch @ '1'..='9')) => {
                let target = (ch as usize) - ('1' as usize);
                if target < accounts.len() {
                    cursor = target;
                    selected[target] = !selected[target];
                }
            }
            Ok(Key::Enter) => {
                clear_picker_frame(&term, prev_lines);
                let indices: Vec<usize> = selected
                    .iter()
                    .enumerate()
                    .filter_map(|(i, &checked)| checked.then_some(i))
                    .collect();
                return Ok(Some(indices));
            }
            Ok(Key::Escape) | Ok(Key::Char('q')) => {
                clear_picker_frame(&term, prev_lines);
                return Ok(None);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                clear_picker_frame(&term, prev_lines);
                return Ok(None);
            }
            Err(e) => {
                clear_picker_frame(&term, prev_lines);
                return Err(format!("Interactive selection failed: {e}"));
            }
            _ => {}
        }
    }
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
                group_models: BTreeMap::from([
                    (
                        "gemini".into(),
                        vec!["Gemini 4 Neon".into(), "Gemini 4 Carbon".into()],
                    ),
                    ("3p".into(), vec!["Claude Opus 5.5".into()]),
                ]),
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
    fn test_render_picker_frame_never_exceeds_width_across_terminal_sizes() {
        let now = dt("2026-12-01T14:00:00Z");
        let mut acc1 = full_account(now);
        acc1.email = "bloom.reedy4g+very.long.email.address@icloud.com".into();
        acc1.alias = Some("Bắp Cải".into());
        let mut acc2 = full_account(now);
        acc2.id = "team@example.com::chatgpt".into();
        acc2.email = "mrcatcat1996@gmail.com".into();
        acc2.alias = None;
        acc2.auth_method = Some("chatgpt".into());
        acc2.plan_tier = Some("Team".into());
        acc2.account_name = Some("CongMinhTeam".into());
        let mut cb = BTreeMap::new();
        cb.insert(
            "codex-5h".into(),
            QuotaBucket {
                remaining_fraction: Some(1.0),
                remaining_amount: None,
                reset_time: Some(now + Duration::minutes(293)),
                reset_in_seconds: Some(293 * 60),
                disabled: false,
            },
        );
        cb.insert(
            "codex-weekly".into(),
            QuotaBucket {
                remaining_fraction: Some(0.04),
                remaining_amount: None,
                reset_time: Some(now + Duration::hours(40)),
                reset_in_seconds: Some(40 * 3600),
                disabled: false,
            },
        );
        acc2.quota = Some(QuotaSnapshot {
            fetched_at: now,
            buckets: cb,
            reset_credits: None,
            group_models: BTreeMap::new(),
        });
        let accounts = vec![acc1, acc2];
        let sel = vec![true, false];

        for width in [36usize, 50, 65, 79, 84, 120] {
            for color in [false, true] {
                for multi in [false, true] {
                    let frame = render_picker_frame(&PickerState {
                        title: "Switch Codex Account",
                        accounts: &accounts,
                        active_id: Some("team@example.com::chatgpt"),
                        cursor: 1,
                        scroll_offset: 0,
                        max_visible: 5,
                        selected: multi.then_some(sel.as_slice()),
                        width,
                        now,
                        opts: RenderOptions { color },
                    });
                    let expected_max = width.clamp(30, CARD_WIDTH);
                    for line in &frame {
                        let w = measure_text_width(line);
                        assert!(
                            w <= expected_max,
                            "picker line exceeded width {expected_max} (got {w}, color={color}, multi={multi}): {line:?}"
                        );
                    }
                }
            }
        }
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
