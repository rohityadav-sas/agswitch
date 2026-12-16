use chrono::TimeZone;

use crate::accounts::{DoctorLevel, DoctorLine, ReloadMode, ReloadOutcome, SwitchOutcome};
use crate::model::{AccountView, QuotaBucket, QuotaGroup, TokenLevel};
use crate::ui;
use crate::util::{self, Styled};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    Good,
    Warn,
    Bad,
}

impl Level {
    fn from_fraction(fraction: f64) -> Self {
        if fraction >= 0.5 {
            Level::Good
        } else if fraction >= 0.2 {
            Level::Warn
        } else {
            Level::Bad
        }
    }

    fn from_pct(pct: u8) -> Self {
        if pct >= 50 {
            Level::Good
        } else if pct >= 20 {
            Level::Warn
        } else {
            Level::Bad
        }
    }
}

fn level_text(text: &str, level: Level) -> String {
    match level {
        Level::Good => text.green().to_string(),
        Level::Warn => text.yellow().to_string(),
        Level::Bad => text.red().bold().to_string(),
    }
}

fn pct_text(fraction: f64) -> String {
    let text = format!("{:>3}%", util::pct(fraction));
    level_text(&text, Level::from_fraction(fraction))
}

fn bucket_key(bucket: &QuotaBucket) -> String {
    let raw = match bucket.window.as_deref() {
        Some("weekly") => "wk".to_string(),
        Some("5h") => "5h".to_string(),
        Some(other) => other.to_string(),
        None => bucket_short(&bucket.name),
    };
    util::truncate_display(&raw, 3)
}

pub fn bucket_short(name: &str) -> String {
    let lower = name.to_lowercase();
    if lower.contains("weekly") {
        "wk".into()
    } else if lower.contains("5-hour") || lower.contains("5 hour") || lower.contains("five hour") {
        "5h".into()
    } else {
        name.to_string()
    }
}

pub fn group_short(name: &str) -> String {
    let lower = name.to_lowercase();
    if lower.starts_with("gemini") {
        "Gemini".into()
    } else if lower.contains("claude") {
        "Claude/GPT".into()
    } else {
        name.to_string()
    }
}

fn plan_short(name: &str) -> String {
    let mut name = name.trim();
    if let Some(rest) = name.strip_prefix("Antigravity ") {
        name = rest;
    }
    if let Some(rest) = name.strip_prefix("Google ") {
        name = rest;
    }
    if let Some(rest) = name.strip_suffix(" Quota") {
        name = rest;
    }
    if name.is_empty() {
        "n/a".into()
    } else {
        name.to_string()
    }
}

fn token_short(view: &AccountView) -> (String, TokenLevel) {
    let (status, level) = view.token_status();
    let short = match status.as_str() {
        "sign-in required" => "reauth".to_string(),
        "token expired (auto-refresh)" => "expired".to_string(),
        "token expired" => "expired".to_string(),
        "token ok" => "ok".to_string(),
        other => other.strip_prefix("token ").unwrap_or(other).to_string(),
    };
    (short, level)
}

fn credits_short(view: &AccountView) -> Option<String> {
    let credits = view.credits.as_ref()?;
    match (credits.prompt, credits.flow) {
        (Some(prompt), Some(flow)) => Some(format!("{prompt}p/{flow}f")),
        (Some(prompt), None) => Some(format!("{prompt}p")),
        (None, Some(flow)) => Some(format!("{flow}f")),
        (None, None) => None,
    }
}

const TABLE_CELL: usize = 27;
const CARD_INNER: usize = 58;

/// A quota group reduced to the two windows Antigravity exposes.
struct GroupInfo<'a> {
    name: String,
    weekly: Option<&'a QuotaBucket>,
    five: Option<&'a QuotaBucket>,
    extras: Vec<&'a QuotaBucket>,
}

fn bucket_pct(bucket: &QuotaBucket) -> u8 {
    util::pct(bucket.remaining)
}

fn reset_secs(bucket: &QuotaBucket) -> Option<i64> {
    let dt = util::parse_rfc3339(bucket.reset_time.as_deref()?)?;
    Some((dt - chrono::Utc::now()).num_seconds().max(0))
}

fn fmt_dur(secs: i64) -> String {
    let secs = secs.max(0);
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let minutes = (secs % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    }
}

fn reset_short_design(bucket: &QuotaBucket) -> String {
    reset_secs(bucket)
        .map(fmt_dur)
        .unwrap_or_else(|| "?".into())
}

fn reset_label(bucket: &QuotaBucket) -> String {
    match reset_secs(bucket) {
        Some(0) => "ready".into(),
        Some(secs) => format!("resets in {}", fmt_dur(secs)),
        None => String::new(),
    }
}

fn group_info(group: &QuotaGroup) -> GroupInfo<'_> {
    let mut weekly = None;
    let mut five = None;
    let mut extras = Vec::new();
    for bucket in &group.buckets {
        match bucket_key(bucket).as_str() {
            "wk" => weekly = Some(bucket),
            "5h" => five = Some(bucket),
            _ => extras.push(bucket),
        }
    }
    GroupInfo {
        name: group_short(&group.name),
        weekly,
        five,
        extras,
    }
}

fn groups_of(view: &AccountView) -> Vec<GroupInfo<'_>> {
    view.quota
        .as_ref()
        .map(|quota| {
            quota
                .groups
                .iter()
                .filter(|group| !group.buckets.is_empty())
                .map(group_info)
                .collect()
        })
        .unwrap_or_default()
}

fn find_group<'a>(view: &'a AccountView, name: &str) -> Option<GroupInfo<'a>> {
    groups_of(view)
        .into_iter()
        .find(|group| group.name.eq_ignore_ascii_case(name))
}

fn group_names(views: &[&AccountView]) -> Vec<String> {
    let mut names = Vec::new();
    for view in views {
        for group in groups_of(view) {
            if !names
                .iter()
                .any(|name: &String| name.eq_ignore_ascii_case(&group.name))
            {
                names.push(group.name);
            }
        }
    }
    names
}

fn group_score(group: &GroupInfo<'_>) -> u8 {
    let mut values: Vec<u8> = Vec::new();
    if let Some(bucket) = group.weekly {
        values.push(bucket_pct(bucket));
    }
    if let Some(bucket) = group.five {
        values.push(bucket_pct(bucket));
    }
    for bucket in &group.extras {
        values.push(bucket_pct(bucket));
    }
    values.into_iter().min().unwrap_or(100)
}

fn bar(pct: u8, width: usize) -> String {
    let pct = pct.min(100);
    let halves = ((pct as f64 / 100.0) * (width * 2) as f64).round() as usize;
    let full = halves / 2;
    let half = halves % 2;
    let mut filled = "━".repeat(full);
    if half == 1 {
        filled.push('╸');
    }
    let empty = "─".repeat(width.saturating_sub(full + half));
    format!(
        "{}{}",
        level_text(&filled, Level::from_pct(pct)),
        empty.dimmed()
    )
}

/// Most common email domain, if at least two accounts share it. The table can
/// then show local parts and print the domain once in the header.
fn common_domain(views: &[&AccountView]) -> Option<String> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for view in views {
        let Some((_, domain)) = view.email.rsplit_once('@') else {
            continue;
        };
        if domain.is_empty() {
            continue;
        }
        let domain = domain.to_ascii_lowercase();
        match counts.iter_mut().find(|(name, _)| *name == domain) {
            Some((_, count)) => *count += 1,
            None => counts.push((domain, 1)),
        }
    }
    counts
        .into_iter()
        .filter(|(_, count)| *count >= 2)
        .max_by_key(|(_, count)| *count)
        .map(|(domain, _)| domain)
}

fn account_header(common: Option<&str>) -> String {
    match common {
        Some(domain) => format!("Account ({domain})"),
        None => "Account".into(),
    }
}

fn account_text(view: &AccountView, common: Option<&str>) -> String {
    if let Some(common) = common
        && let Some((local, domain)) = view.email.rsplit_once('@')
        && domain.eq_ignore_ascii_case(common)
    {
        return local.to_string();
    }
    view.email.clone()
}

fn account_width(views: &[&AccountView], common: Option<&str>) -> usize {
    let header = account_header(common);
    views
        .iter()
        .map(|view| util::visible_width(&account_text(view, common)))
        .chain(std::iter::once(util::visible_width(&header)))
        .max()
        .unwrap_or(6)
        .clamp(8, 26)
}

fn table_width(views: &[&AccountView]) -> usize {
    let names = visible_group_names(views);
    let groups = if names.is_empty() {
        0
    } else {
        names.len() * (2 + TABLE_CELL) + names.len() - 1
    };
    7 + account_width(views, common_domain(views).as_deref()) + groups
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Readiness {
    Ready,
    Limited,
    Unknown,
}

fn readiness(view: &AccountView) -> Readiness {
    let Some(quota) = &view.quota else {
        return Readiness::Unknown;
    };
    let mut any_bucket = false;
    let mut any_remaining = false;
    for group in &quota.groups {
        for bucket in &group.buckets {
            any_bucket = true;
            if util::pct(bucket.remaining) > 0 {
                any_remaining = true;
            }
        }
    }
    if any_remaining {
        Readiness::Ready
    } else if any_bucket {
        Readiness::Limited
    } else {
        Readiness::Unknown
    }
}

pub fn sort_ready(views: &mut [AccountView]) {
    views.sort_by_key(readiness);
}

fn next_limited_reset(views: &[&AccountView]) -> Option<i64> {
    views
        .iter()
        .filter(|view| readiness(view) == Readiness::Limited)
        .flat_map(|view| groups_of(view))
        .flat_map(|group| {
            let mut buckets = Vec::new();
            if let Some(bucket) = group.weekly {
                buckets.push(bucket);
            }
            if let Some(bucket) = group.five {
                buckets.push(bucket);
            }
            buckets.extend(group.extras);
            buckets
        })
        .filter(|bucket| bucket_pct(bucket) == 0)
        .filter_map(reset_secs)
        .filter(|secs| *secs > 0)
        .min()
}

fn visible_group_names(views: &[&AccountView]) -> Vec<String> {
    let total = views.len();
    group_names(views)
        .into_iter()
        .filter(|name| {
            let count = views
                .iter()
                .filter(|view| find_group(view, name).is_some())
                .count();
            count * 2 >= total
        })
        .collect()
}

fn hidden_group_notes(views: &[&AccountView]) -> Vec<String> {
    let total = views.len();
    group_names(views)
        .into_iter()
        .filter_map(|name| {
            let count = views
                .iter()
                .filter(|view| find_group(view, &name).is_some())
                .count();
            (count > 0 && count * 2 < total).then(|| format!("{name}: {count} of {total}"))
        })
        .collect()
}

/// Return the 1-based account number with the best headroom per group. This
/// always runs on the full account list, so a filter cannot manufacture a
/// misleading "best" star.
fn best_accounts(views: &[AccountView], names: &[String]) -> Vec<Option<usize>> {
    names
        .iter()
        .map(|name| {
            let mut best: Option<(usize, u8)> = None;
            for view in views {
                // Cached quota is still useful for choosing the best account
                // even when the latest refresh failed.
                if view.quota.is_none() {
                    continue;
                }
                let Some(group) = find_group(view, name) else {
                    continue;
                };
                let score = group_score(&group);
                if score == 0 {
                    continue;
                }
                match best {
                    Some((_, top)) if score < top || (score == top && !view.active) => {}
                    _ => best = Some((view.number, score)),
                }
            }
            best.map(|(number, _)| number)
        })
        .collect()
}

fn table_cell(group: Option<&GroupInfo<'_>>, is_best: bool) -> String {
    let Some(group) = group else {
        return util::pad_visible(&"—".dimmed(), TABLE_CELL);
    };
    let primary = group
        .weekly
        .or(group.five)
        .or_else(|| group.extras.first().copied());
    let pct = primary.map(bucket_pct).unwrap_or(100);
    let star = if is_best {
        "★".yellow().bold()
    } else {
        " ".to_string()
    };
    let pct_text = level_text(&format!("{pct:>3}%"), Level::from_pct(pct));

    let tail = if let Some(bucket) = group.weekly.filter(|bucket| bucket_pct(bucket) == 0) {
        format!("wk in {}", reset_short_design(bucket)).red()
    } else if let Some(bucket) = group.five.filter(|bucket| bucket_pct(bucket) == 0) {
        format!("5h in {}", reset_short_design(bucket)).red()
    } else if group.weekly.is_some() {
        group
            .five
            .map(|bucket| {
                let pct = bucket_pct(bucket);
                format!(
                    "{}{}",
                    "5h ".dimmed(),
                    level_text(&format!("{pct:>3}%"), Level::from_pct(pct))
                )
            })
            .unwrap_or_default()
    } else {
        String::new()
    };
    let tail = util::pad_visible(&tail, 12);
    format!("{star}{} {pct_text}  {tail}", bar(pct, 8))
}

/// Filter accounts for display. The full list stays authoritative for account
/// numbers and the `★` best-account marker.
fn shown<'a>(views: &'a [AccountView], filter: Option<&str>) -> Vec<&'a AccountView> {
    views
        .iter()
        .filter(|view| filter.is_none_or(|query| view.matches_filter(query)))
        .collect()
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ViewOptions<'a> {
    pub filter: Option<&'a str>,
    pub force_compact: bool,
    pub ready_first: bool,
}

fn table_lines(all: &[AccountView], shown: &[&AccountView], ready_first: bool) -> Vec<String> {
    let common = common_domain(shown);
    let ew = account_width(shown, common.as_deref());
    let names = visible_group_names(shown);
    let best = best_accounts(all, &names);
    let header_label = util::truncate_display(&account_header(common.as_deref()), ew);

    let mut header = format!("  {:>2}  {} ", "#", util::pad_display(&header_label, ew)).dimmed();
    for (index, name) in names.iter().enumerate() {
        if index > 0 {
            header.push(' ');
        }
        header.push_str(&format!(
            "{} {}",
            "│".dimmed(),
            util::pad_display(name, TABLE_CELL).bold()
        ));
    }

    let mut body = Vec::new();
    for view in shown {
        let number = view.number;
        let marker = if view.active {
            "●".green().bold()
        } else {
            "○".dimmed()
        };
        let num = util::pad_left_visible(&number.to_string(), 2).dimmed();
        let label = util::truncate_display(&account_text(view, common.as_deref()), ew);
        let email = util::pad_display(&label, ew);
        let email = if view.active {
            email.bold()
        } else if ready_first && readiness(view) == Readiness::Limited {
            email.dimmed()
        } else {
            email
        };
        let warn = if view.error.is_some() {
            " !".red().bold().to_string()
        } else {
            String::new()
        };
        let head = format!("{marker} {num}  {email}{warn} ");

        if let Some(error) = view.error.as_ref().filter(|_| view.quota.is_none()) {
            body.push(format!(
                "{head}{} {}  {}",
                "│".dimmed(),
                util::truncate_display(error, 40).red(),
                format!("→ ag login {number}").dimmed()
            ));
            continue;
        }

        let mut row = head;
        for (group_index, name) in names.iter().enumerate() {
            if group_index > 0 {
                row.push(' ');
            }
            row.push_str(&"│".dimmed());
            row.push(' ');
            let group = find_group(view, name);
            row.push_str(&table_cell(
                group.as_ref(),
                best[group_index] == Some(view.number),
            ));
        }
        body.push(row);
    }

    let width = std::iter::once(&header)
        .chain(body.iter())
        .map(|line| util::visible_width(line))
        .max()
        .unwrap_or(0);
    let mut lines = vec![header];
    lines.push(format!(
        "  {}",
        "─".repeat(width.saturating_sub(2)).dimmed()
    ));
    lines.extend(body);
    lines
}

fn reset_compact(bucket: &QuotaBucket) -> String {
    let Some(secs) = reset_secs(bucket) else {
        return "?".into();
    };
    let secs = secs.max(0);
    if secs >= 86_400 {
        format!("{}d", secs / 86_400)
    } else if secs >= 3_600 {
        format!("{}h", secs / 3_600)
    } else {
        format!("{}m", secs.max(60) / 60)
    }
}

fn zero_reset(group: &GroupInfo<'_>) -> Option<String> {
    let bucket = group
        .weekly
        .filter(|bucket| bucket_pct(bucket) == 0)
        .or_else(|| group.five.filter(|bucket| bucket_pct(bucket) == 0))
        .or_else(|| {
            group
                .extras
                .iter()
                .copied()
                .find(|bucket| bucket_pct(bucket) == 0)
        })?;
    Some(reset_compact(bucket))
}

fn compact_cell(group: &GroupInfo<'_>, with_name: bool) -> String {
    let pct = group_score(group);
    let level = level_text(&format!("{pct:>3}%"), Level::from_pct(pct));
    let mut cell = if with_name {
        format!(
            "{} {} {}",
            util::pad_display(&group.name, 10).dimmed(),
            bar(pct, 6),
            level
        )
    } else {
        format!("{} {}", bar(pct, 6), level)
    };
    if pct == 0
        && let Some(reset) = zero_reset(group)
    {
        cell.push_str(&format!(" {}", reset.dimmed()));
    }
    cell
}

fn compact_lines(shown: &[&AccountView], show_header: bool, ready_first: bool) -> Vec<String> {
    let common = common_domain(shown);
    let ew = account_width(shown, common.as_deref());
    let names = visible_group_names(shown);
    let one_group = show_header && names.len() == 1;

    let mut header = String::new();
    if one_group {
        let label = util::truncate_display(&account_header(common.as_deref()), ew);
        header = format!(
            "  {:>2}  {}  {} {}",
            "#",
            util::pad_display(&label, ew).dimmed(),
            "│".dimmed(),
            names[0].bold()
        );
    }

    let mut body = Vec::new();
    for view in shown {
        let exhausted = ready_first && readiness(view) == Readiness::Limited;
        let marker = if view.active {
            "●".green().bold()
        } else {
            "○".dimmed()
        };
        let label = util::truncate_display(&account_text(view, common.as_deref()), ew);
        let email = util::pad_display(&label, ew);
        let email = if view.active {
            email.bold()
        } else if exhausted {
            email.dimmed()
        } else {
            email
        };
        let num = util::pad_left_visible(&view.number.to_string(), 2).dimmed();
        let mut line = format!("{marker} {num}  {email}  ");
        if let Some(error) = view.error.as_ref().filter(|_| view.quota.is_none()) {
            if one_group {
                line.push_str(&format!("{} ", "│".dimmed()));
            }
            line.push_str(&format!(
                "{} {}",
                "✗".red().bold(),
                util::truncate_display(error, 40).red()
            ));
        } else {
            if view.error.is_some() {
                line.push_str(&format!("{} ", "!".red().bold()));
            }
            let mut cells = Vec::new();
            for name in &names {
                let Some(group) = find_group(view, name) else {
                    continue;
                };
                cells.push(compact_cell(&group, !one_group));
            }
            if cells.is_empty() {
                line.push_str(&"no quota".dimmed());
            } else if one_group {
                line.push_str(&format!(
                    "{} {}",
                    "│".dimmed(),
                    cells.join(&format!(" {} ", "│".dimmed()))
                ));
            } else {
                line.push_str(&cells.join(&format!(" {} ", "│".dimmed())));
            }
        }
        body.push(line);
    }

    if one_group {
        let width = std::iter::once(&header)
            .chain(body.iter())
            .map(|line| util::visible_width(line))
            .max()
            .unwrap_or(0);
        let mut lines = vec![header];
        lines.push(format!(
            "  {}",
            "─".repeat(width.saturating_sub(2)).dimmed()
        ));
        lines.extend(body);
        lines
    } else {
        body
    }
}

fn card_row(content: &str) -> String {
    format!(
        "{}{}{}",
        "│".dimmed(),
        util::pad_visible(content, CARD_INNER),
        "│".dimmed()
    )
}

fn plan_label(plan: &str) -> String {
    let lower = plan.to_lowercase();
    if lower.contains("ultra") {
        plan.violet().bold()
    } else if lower.contains("pro") {
        plan.blue().bold()
    } else {
        plan.dimmed()
    }
}

fn limit_row(label: &str, bucket: &QuotaBucket) -> String {
    let pct = bucket_pct(bucket);
    card_row(&format!(
        "    {} {} {}  {}",
        util::pad_display(label, 7).dimmed(),
        bar(pct, 20),
        level_text(&format!("{pct:>3}%"), Level::from_pct(pct)),
        reset_label(bucket).dimmed()
    ))
}

fn card_lines(view: &AccountView) -> Vec<String> {
    let plan = plan_short(&view.tier_name());
    let plan_styled = plan_label(&plan);
    let marker = if view.active {
        "●".green().bold()
    } else {
        "○".dimmed()
    };
    let num = format!("#{} ", view.number).dimmed();
    let available = CARD_INNER
        .saturating_sub(
            2 + 4 + util::visible_width(&num) + util::visible_width(&plan_styled) + 2 + 1,
        )
        .max(8);
    let email = util::truncate_display(&view.email, available);
    let left = format!(" {} {}{} ", marker, num, email.bold());
    let right = format!(" {} ", plan_styled);
    let fill = CARD_INNER
        .saturating_sub(2 + util::visible_width(&left) + util::visible_width(&right))
        .max(1);
    let mut lines = vec![format!(
        "{}{}{}{}{}",
        "╭─".dimmed(),
        left,
        "─".repeat(fill).dimmed(),
        right,
        "─╮".dimmed()
    )];

    if let Some(error) = view.error.as_ref().filter(|_| view.quota.is_none()) {
        lines.push(card_row(""));
        lines.push(card_row(&format!(
            "  {} {}",
            "✗".red().bold(),
            util::truncate_display(error, 52).red()
        )));
    } else {
        if let Some(error) = &view.error {
            lines.push(card_row(""));
            lines.push(card_row(&format!(
                "  {} {}",
                "!".yellow().bold(),
                util::truncate_display(error, 52).yellow()
            )));
        }
        let groups = groups_of(view);
        if groups.is_empty() {
            lines.push(card_row(""));
            lines.push(card_row(&format!(
                "  {} {}",
                "quota".dimmed(),
                "no data".dimmed()
            )));
        }
        for group in &groups {
            lines.push(card_row(""));
            let worst = group_score(group);
            lines.push(card_row(&format!(
                "  {} {}",
                level_text("◆", Level::from_pct(worst)),
                group.name.bold()
            )));
            if let Some(bucket) = group.weekly {
                lines.push(limit_row("Weekly", bucket));
            }
            if let Some(bucket) = group.five {
                lines.push(limit_row("5h", bucket));
            }
            for bucket in &group.extras {
                lines.push(limit_row(&util::truncate_display(&bucket.name, 7), bucket));
            }
        }
    }

    let mut meta = Vec::new();
    if let Some(credits) = credits_short(view) {
        meta.push(credits.dimmed());
    }
    let (token, token_level) = token_short(view);
    let token_level = match token_level {
        TokenLevel::Good => Level::Good,
        TokenLevel::Warn => Level::Warn,
        TokenLevel::Bad => Level::Bad,
    };
    meta.push(level_text(&format!("token {token}"), token_level));
    meta.push(format!("updated {}", view.updated()).dimmed());
    lines.push(card_row(""));
    lines.push(card_row(&format!("  {}", meta.join(&" · ".dimmed()))));

    let mut hints = Vec::new();
    if view.reauth_required || view.error.is_some() {
        hints.push(format!(
            "{} {}",
            "fix →".dimmed(),
            format!("ag login {}", view.number).bold()
        ));
    } else if !view.active {
        hints.push(format!(
            "{} {}",
            "switch →".dimmed(),
            format!("ag {}", view.number).bold()
        ));
    }
    let lower_plan = plan.to_lowercase();
    if lower_plan.contains("pro") && !lower_plan.contains("ultra") {
        hints.push(format!(
            "{} {}",
            "Higher limits on".dimmed(),
            "AI Ultra".blue()
        ));
    }
    if !hints.is_empty() {
        lines.push(format!(
            "{}{}{}",
            "├".dimmed(),
            "─".repeat(CARD_INNER).dimmed(),
            "┤".dimmed()
        ));
        for hint in hints {
            lines.push(card_row(&format!("  {hint}")));
        }
    }
    lines.push(format!(
        "{}{}{}",
        "╰".dimmed(),
        "─".repeat(CARD_INNER).dimmed(),
        "╯".dimmed()
    ));
    lines
}

fn footer_line(
    views: &[AccountView],
    app_running: bool,
    daemon_version: Option<&str>,
    daemon_port: Option<u16>,
    extra: Option<&str>,
) -> String {
    let mut parts = Vec::new();
    parts.push(if app_running {
        "app up".green().to_string()
    } else {
        "app down".yellow().to_string()
    });
    if app_running {
        let mut info = String::new();
        if let Some(version) = daemon_version {
            info.push_str(&format!("LS {version}"));
        }
        if let Some(port) = daemon_port {
            if !info.is_empty() {
                info.push(' ');
            }
            info.push_str(&format!(":{port}"));
        }
        if !info.is_empty() {
            parts.push(info.dimmed());
        }
    }
    if let Some(ts) = views.iter().filter_map(|view| view.fetched_at).max() {
        parts.push(format!("updated {}", util::relative_from_ts(ts)).dimmed());
    }
    if let Some(extra) = extra {
        parts.push(extra.dimmed());
    }
    format!("  {}", parts.join(&" · ".dimmed()))
}

pub fn dashboard_lines(
    views: &[AccountView],
    app_running: bool,
    daemon_version: Option<&str>,
    daemon_port: Option<u16>,
    extra_footer: Option<&str>,
    options: ViewOptions<'_>,
) -> Vec<String> {
    let mut visible = shown(views, options.filter);
    if options.ready_first {
        visible.sort_by_key(|view| readiness(view));
    }
    let mut lines = Vec::new();
    if views.is_empty() {
        lines.push(format!("  {}", "No saved accounts.".yellow()));
        lines.push(format!("  {}  {}", "Add one:".dimmed(), "ag add".bold()));
    } else if visible.is_empty() {
        let query = options.filter.unwrap_or_default();
        lines.push(format!(
            "  {} {}",
            "No accounts match".yellow(),
            format!("\"{query}\"").bold()
        ));
        lines.push(format!(
            "  {}",
            "run ag without --filter to show all".dimmed()
        ));
    } else if options.force_compact || table_width(&visible) > terminal_width() {
        lines.extend(compact_lines(
            &visible,
            visible.len() > 1,
            options.ready_first,
        ));
    } else {
        lines.extend(table_lines(views, &visible, options.ready_first));
    }
    let mut extra_parts = Vec::new();
    if let Some(extra) = extra_footer {
        extra_parts.push(extra.to_string());
    }
    if let Some(query) = options.filter {
        extra_parts.push(format!(
            "showing {} of {} · filter \"{query}\"",
            visible.len(),
            views.len()
        ));
    }
    if options.ready_first {
        let ready = visible
            .iter()
            .filter(|view| readiness(view) == Readiness::Ready)
            .count();
        let limited = visible
            .iter()
            .filter(|view| readiness(view) == Readiness::Limited)
            .count();
        if ready + limited > 0 {
            let mut summary = format!("{ready} ready · {limited} limited");
            if let Some(secs) = next_limited_reset(&visible) {
                summary.push_str(&format!(" · next reset {}", fmt_dur(secs)));
            }
            extra_parts.push(summary);
        }
    }
    for note in hidden_group_notes(&visible) {
        extra_parts.push(note);
    }
    let extra = (!extra_parts.is_empty()).then(|| extra_parts.join(" · "));
    lines.push(String::new());
    lines.push(footer_line(
        views,
        app_running,
        daemon_version,
        daemon_port,
        extra.as_deref(),
    ));
    lines
}

pub fn print_dashboard(
    views: &[AccountView],
    app_running: bool,
    daemon_version: Option<&str>,
    daemon_port: Option<u16>,
    extra_footer: Option<&str>,
    options: ViewOptions<'_>,
) {
    for line in dashboard_lines(
        views,
        app_running,
        daemon_version,
        daemon_port,
        extra_footer,
        options,
    ) {
        println!("{line}");
    }
}

pub fn print_cards(views: &[AccountView], options: ViewOptions<'_>) {
    let mut visible = shown(views, options.filter);
    if options.ready_first {
        visible.sort_by_key(|view| readiness(view));
    }
    if views.is_empty() {
        println!("  {}", "No saved accounts.".yellow());
        println!("  {}  {}", "Add one:".dimmed(), "ag add".bold());
        return;
    }
    if visible.is_empty() {
        let query = options.filter.unwrap_or_default();
        println!(
            "  {} {}",
            "No accounts match".yellow(),
            format!("\"{query}\"").bold()
        );
        println!("  {}", "run ag without --filter to show all".dimmed());
        return;
    }
    if options.force_compact || terminal_width() < 62 {
        for line in compact_lines(&visible, visible.len() > 1, options.ready_first) {
            println!("{line}");
        }
        return;
    }
    for (index, view) in visible.iter().enumerate() {
        if index > 0 {
            println!();
        }
        for line in card_lines(view) {
            println!("{line}");
        }
    }
}

pub fn print_card(view: &AccountView) {
    if terminal_width() < 62 {
        let views = [view];
        for line in compact_lines(&views, false, false) {
            println!("{line}");
        }
        return;
    }
    for line in card_lines(view) {
        println!("{line}");
    }
}

fn reset_time_short(reset: Option<&str>) -> String {
    let Some(reset) = reset else {
        return "ready".into();
    };
    let Some(dt) = util::parse_rfc3339(reset) else {
        return "?".into();
    };
    let now = chrono::Utc::now();
    if dt <= now {
        return if (now - dt).num_seconds() < 300 {
            "soon".into()
        } else {
            "closed".into()
        };
    }
    let secs = (dt - now).num_seconds();
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let minutes = (secs % 3_600) / 60;
    if days > 0 {
        format!("{days}d{hours}h")
    } else if hours > 0 {
        format!("{hours}h{minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m")
    } else {
        format!("{secs}s")
    }
}

fn reset_short(bucket: &QuotaBucket) -> String {
    reset_time_short(bucket.reset_time.as_deref())
}

fn bucket_text(bucket: &QuotaBucket) -> String {
    format!(
        "{} {} {}",
        util::pad_display(&bucket_key(bucket), 2).dimmed(),
        pct_text(bucket.remaining),
        reset_short(bucket).dimmed()
    )
}

fn missing_quota(view: &AccountView) -> Vec<String> {
    if let Some(err) = &view.error {
        vec![format!(
            "{} {}",
            "quota".dimmed(),
            util::truncate_display(err, 70).red()
        )]
    } else if view.reauth_required {
        vec![format!(
            "{} {}",
            "quota".dimmed(),
            "reauth required".yellow()
        )]
    } else {
        vec![format!("{} {}", "quota".dimmed(), "no data".dimmed())]
    }
}

fn group_lines(view: &AccountView) -> Vec<String> {
    let Some(quota) = &view.quota else {
        return missing_quota(view);
    };
    let mut lines = Vec::new();
    for group in &quota.groups {
        let parts: Vec<String> = group.buckets.iter().map(bucket_text).collect();
        if !parts.is_empty() {
            lines.push(format!(
                "{}  {}",
                util::pad_display(&group_short(&group.name), 6).dimmed(),
                parts.join("  ")
            ));
        }
    }
    if lines.is_empty() {
        missing_quota(view)
    } else {
        lines
    }
}

fn quota_inline(view: &AccountView) -> String {
    let Some(quota) = &view.quota else {
        return missing_quota(view)
            .first()
            .cloned()
            .unwrap_or_else(|| "no quota".into());
    };
    let groups: Vec<String> = quota
        .groups
        .iter()
        .filter_map(|group| {
            let parts: Vec<String> = group.buckets.iter().map(bucket_text).collect();
            if parts.is_empty() {
                None
            } else {
                Some(format!(
                    "{} {}",
                    group_short(&group.name).dimmed(),
                    parts.join("  ")
                ))
            }
        })
        .collect();
    if groups.is_empty() {
        missing_quota(view)
            .first()
            .cloned()
            .unwrap_or_else(|| "no quota".into())
    } else {
        groups.join("  |  ")
    }
}

fn push_app(
    parts: &mut Vec<String>,
    app_running: bool,
    daemon_version: Option<&str>,
    daemon_port: Option<u16>,
) {
    parts.push(if app_running {
        "app up".green().to_string()
    } else {
        "app down".yellow().to_string()
    });
    if app_running {
        let mut info = String::new();
        if let Some(version) = daemon_version {
            info.push_str(&format!("LS {version}"));
        }
        if let Some(port) = daemon_port {
            if !info.is_empty() {
                info.push(' ');
            }
            info.push_str(&format!(":{port}"));
        }
        if !info.is_empty() {
            parts.push(info.dimmed());
        }
    }
}

fn masthead(prefix: &str, parts: Vec<String>) {
    let mut all = vec![prefix.bold().to_string()];
    all.extend(parts);
    println!("{}", all.join(" | "));
}

pub fn print_status(
    view: Option<&AccountView>,
    app_running: bool,
    daemon_version: Option<&str>,
    daemon_port: Option<u16>,
    active_email: Option<&str>,
) {
    let mut parts = vec!["status".dimmed()];
    push_app(&mut parts, app_running, daemon_version, daemon_port);
    masthead("ag", parts);
    println!();

    match view {
        Some(view) => {
            let marker = if view.active {
                "*".green().bold().to_string()
            } else {
                String::new()
            };
            let name = view
                .name
                .as_deref()
                .filter(|n| !n.trim().is_empty())
                .map(|n| format!("  {}", n.dimmed()))
                .unwrap_or_default();
            println!(
                "{}  {}{}  <{}>{}",
                "active".dimmed(),
                view.display_label().bold(),
                marker,
                view.email.dimmed(),
                name
            );

            let (token, token_level) = token_short(view);
            let expiry = view
                .token_expires_at
                .and_then(|ts| chrono::Utc.timestamp_opt(ts, 0).single())
                .map(|dt| format!(" (exp {})", util::local_short(dt)))
                .unwrap_or_default();
            let token = level_text(
                &format!("{token}{expiry}"),
                match token_level {
                    TokenLevel::Good => Level::Good,
                    TokenLevel::Warn => Level::Warn,
                    TokenLevel::Bad => Level::Bad,
                },
            );
            let mut meta = vec![plan_short(&view.tier_name()).dimmed(), token];
            if let Some(credits) = credits_short(view) {
                meta.push(credits.dimmed());
            }
            meta.push(view.updated().dimmed());
            println!("        {}", meta.join(" | "));

            for line in group_lines(view) {
                println!("        {line}");
            }
        }
        None => {
            println!("{}  {}", "active".dimmed(), "none".yellow());
            println!("        signed out of the Antigravity keyring");
            if let Some(email) = active_email {
                println!("        last used {}", email.dimmed());
            }
        }
    }
    println!();
}

pub fn print_usage(views: &[&AccountView], include_models: bool) {
    let label_width = views
        .iter()
        .map(|v| v.display_label().chars().count())
        .max()
        .unwrap_or(0)
        .clamp(8, 18);
    for view in views {
        let plain = format!(
            "{}{}",
            util::truncate_display(&view.display_label(), label_width),
            if view.active { "*" } else { "" }
        );
        let label = util::pad_display(&plain, label_width + 1);
        let label = if view.active {
            label.green().bold()
        } else {
            label.bold()
        };
        println!("{}  {}", label, quota_inline(view));
        if include_models && let Some(models) = &view.models {
            for model in models {
                let pct = model
                    .remaining
                    .map(|r| format!("{:>3}%", util::pct(r)))
                    .unwrap_or_else(|| "  ?".into());
                let reset = reset_time_short(model.reset_time.as_deref());
                let reset = if reset == "ready" || reset == "?" {
                    String::new()
                } else {
                    format!("  {}", reset.dimmed())
                };
                println!(
                    "{}  {:<32} {:>4}{}",
                    " ".repeat(label_width + 1),
                    util::truncate_display(&model.name, 32),
                    pct,
                    reset
                );
            }
        }
    }
}

pub fn print_switch(outcome: &SwitchOutcome) {
    if outcome.already_active {
        ui::status(
            ui::Level::Ok,
            format!("{} already active", outcome.label.bold()),
        );
        return;
    }
    let note = if !outcome.app_was_running {
        "applies on next launch"
    } else if outcome.hot_swap {
        if outcome.ui_reloaded {
            "window refreshed"
        } else {
            "window stale: ag reload"
        }
    } else if outcome.restarted {
        "LS restarted"
    } else {
        "keyring slot already in use"
    };
    ui::status(
        ui::Level::Ok,
        format!(
            "{} <{}> {:.1}s",
            outcome.label.bold(),
            outcome.email.dimmed(),
            outcome.duration_ms as f64 / 1000.0
        ),
    );
    ui::hint(note);
    if outcome.onboarding_notice {
        ui::hint("onboarding marked as seen · ag onboarding off to stop");
    }
}

pub fn print_reload(outcome: &ReloadOutcome) {
    let action = match outcome.mode {
        ReloadMode::Window => "window refreshed",
        ReloadMode::LanguageServer => "LS restarted",
    };
    let who = match (&outcome.label, &outcome.email) {
        (Some(label), Some(email)) => format!("{label} <{email}>"),
        (Some(label), None) => label.clone(),
        (None, Some(email)) => email.clone(),
        (None, None) => String::new(),
    };
    ui::status(ui::Level::Ok, action);
    if !who.is_empty() {
        ui::hint(who);
    }
}

pub fn print_doctor(lines: &[DoctorLine]) {
    println!();
    println!("{}", "ag doctor".bold());
    println!();
    for line in lines {
        let level = match line.level {
            DoctorLevel::Good => ui::Level::Ok,
            DoctorLevel::Warn => ui::Level::Warn,
            DoctorLevel::Bad => ui::Level::Err,
            DoctorLevel::Info => ui::Level::Info,
        };
        println!(
            "  {}  {}  {}",
            ui::glyph(level),
            pad(&line.title, 20).bold(),
            line.detail.dimmed()
        );
    }
    println!();
}

pub fn compact_view(view: &AccountView) -> String {
    format!(
        "{}{}  {}",
        view.display_label(),
        if view.active { "*" } else { "" },
        quota_inline(view)
    )
}

pub fn terminal_width() -> usize {
    #[cfg(unix)]
    {
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut size) };
        if rc == 0 && size.ws_col > 0 {
            return (size.ws_col as usize).clamp(40, 160);
        }
    }
    100
}

fn pad(s: &str, width: usize) -> String {
    util::pad_display(s, width)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{QuotaBucket, QuotaData, QuotaGroup};

    fn view(number: usize, email: &str, remaining: f64) -> AccountView {
        view_groups(number, email, &[("Gemini", remaining)])
    }

    fn view_groups(number: usize, email: &str, groups: &[(&str, f64)]) -> AccountView {
        AccountView {
            number,
            email: email.into(),
            quota: Some(QuotaData {
                groups: groups
                    .iter()
                    .map(|(name, remaining)| QuotaGroup {
                        name: (*name).into(),
                        description: None,
                        buckets: vec![QuotaBucket {
                            id: "weekly".into(),
                            name: "Weekly".into(),
                            window: Some("weekly".into()),
                            remaining: *remaining,
                            reset_time: None,
                        }],
                    })
                    .collect(),
            }),
            ..AccountView::default()
        }
    }

    fn set_reset(views: &mut [AccountView], reset: String) {
        for view in views {
            if let Some(group) = view.quota.as_mut().and_then(|q| q.groups.first_mut())
                && let Some(bucket) = group.buckets.first_mut()
            {
                bucket.reset_time = Some(reset.clone());
            }
        }
    }

    #[test]
    fn best_accounts_returns_numbers_from_the_full_list() {
        let views = vec![
            view(1, "alice@home.example", 0.5),
            view(2, "bob@work.example", 0.9),
            view(3, "carol@work.example", 0.7),
        ];
        let names = vec!["Gemini".to_string()];
        assert_eq!(best_accounts(&views, &names), vec![Some(2)]);
    }

    #[test]
    fn filtered_table_skips_hidden_rows_and_stars() {
        let views = vec![
            view(1, "alice@home.example", 0.9),
            view(2, "bob@work.example", 0.6),
            view(3, "carol@work.example", 0.7),
        ];
        let visible = shown(&views, Some("work"));
        let text = table_lines(&views, &visible, false).join("\n");
        assert!(text.contains("bob"));
        assert!(text.contains("carol"));
        assert!(!text.contains("alice"));
        assert!(
            !text.contains('★'),
            "the best account is filtered out, so no row should be starred"
        );
    }

    #[test]
    fn empty_vault_reports_no_saved_accounts_even_with_a_filter() {
        let text = dashboard_lines(
            &[],
            false,
            None,
            None,
            None,
            ViewOptions {
                filter: Some("work"),
                ..ViewOptions::default()
            },
        )
        .join("\n");
        assert!(text.contains("No saved accounts"));
        assert!(!text.contains("No accounts match"));
    }

    #[test]
    fn common_domain_is_shown_once_in_the_header() {
        let views = vec![
            view(1, "alice@gmail.com", 0.5),
            view(2, "bob@gmail.com", 0.5),
            view(3, "carol@other.example", 0.5),
        ];
        let visible = shown(&views, None);
        let text = table_lines(&views, &visible, false).join("\n");
        assert!(text.contains("Account (gmail.com)"));
        assert!(text.contains("alice"));
        assert!(text.contains("carol@other.example"));
        assert!(!text.contains("alice@gmail.com"));
    }

    #[test]
    fn sparse_groups_are_hidden_and_noted_in_the_footer() {
        let views = vec![
            view(1, "alice@gmail.com", 0.5),
            view(2, "bob@gmail.com", 0.5),
            view_groups(
                3,
                "carol@gmail.com",
                &[("Gemini", 0.5), ("Claude and GPT models", 0.5)],
            ),
        ];
        let visible = shown(&views, None);
        assert_eq!(visible_group_names(&visible), vec!["Gemini"]);
        assert_eq!(
            hidden_group_notes(&visible),
            vec!["Claude/GPT: 1 of 3".to_string()]
        );
        let text =
            dashboard_lines(&views, false, None, None, None, ViewOptions::default()).join("\n");
        assert!(text.contains("Claude/GPT: 1 of 3"));
        assert!(!text.contains("│ Claude/GPT"));
    }

    #[test]
    fn ready_sort_puts_usable_accounts_first() {
        let views = vec![
            view(1, "limited@b.example", 0.0),
            view(2, "ready@a.example", 0.9),
        ];
        let text = dashboard_lines(
            &views,
            false,
            None,
            None,
            None,
            ViewOptions {
                ready_first: true,
                ..ViewOptions::default()
            },
        )
        .join("\n");
        assert!(text.find("ready@a.example").unwrap() < text.find("limited@b.example").unwrap());
        assert!(text.contains("1 ready · 1 limited"));
    }

    #[test]
    fn compact_numbers_align_past_nine() {
        util::set_color_enabled(false);
        let views: Vec<AccountView> = (1..=11)
            .map(|number| view(number, &format!("user{number}@example.com"), 0.5))
            .collect();
        let visible = shown(&views, None);
        let lines = compact_lines(&visible, false, false);
        let ninth = &lines[8];
        let tenth = &lines[9];
        assert!(ninth.contains("○  9  user9"));
        assert!(tenth.contains("○ 10  user10"));
        assert_eq!(ninth.find("user9").unwrap(), tenth.find("user10").unwrap());
    }

    #[test]
    fn compact_header_names_a_single_group_once_and_shows_resets() {
        util::set_color_enabled(false);
        let mut views = vec![
            view(1, "alice@gmail.com", 0.0),
            view(2, "bob@gmail.com", 0.0),
        ];
        set_reset(
            &mut views,
            (chrono::Utc::now() + chrono::Duration::days(4) + chrono::Duration::hours(1))
                .to_rfc3339(),
        );
        let visible = shown(&views, None);
        let text = compact_lines(&visible, true, false).join("\n");
        assert!(text.contains("Account (gmail.com)"));
        assert!(text.contains("│ Gemini"));
        assert_eq!(text.matches("Gemini").count(), 1);
        assert!(text.contains("0% 4d"));
    }

    #[test]
    fn table_resets_use_plain_text() {
        util::set_color_enabled(false);
        let mut views = vec![view(1, "alice@gmail.com", 0.0)];
        set_reset(
            &mut views,
            (chrono::Utc::now() + chrono::Duration::days(4) + chrono::Duration::hours(2))
                .to_rfc3339(),
        );
        let visible = shown(&views, None);
        let text = table_lines(&views, &visible, false).join("\n");
        assert!(text.contains("wk in 4d 1h"));
        assert!(!text.contains('↻'));
    }
}
