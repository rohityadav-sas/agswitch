use std::cmp::Reverse;

use crate::accounts::SwitchOutcome;
use crate::model::{AccountView, QuotaBucket, QuotaGroup, SortBy, SortOrder};
use crate::ui;
use crate::util::{self, Styled};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    Good,
    Warn,
    Bad,
}

impl Level {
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

const TABLE_CELL: usize = 31;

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
    let ts = util::parse_rfc3339(bucket.reset_time.as_deref()?)?;
    Some((ts - util::now_ts()).max(0))
}

fn fmt_dur(secs: i64) -> String {
    let secs = secs.max(0);
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let minutes = (secs % 3_600) / 60;
    if secs < 60 {
        format!("{secs}s")
    } else if days > 0 {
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

fn group_score(group: &GroupInfo<'_>) -> u8 {
    group
        .weekly
        .into_iter()
        .chain(group.five)
        .chain(group.extras.iter().copied())
        .map(bucket_pct)
        .min()
        .unwrap_or(100)
}

pub fn quota_rank(view: &AccountView, names: &[String]) -> Option<(u8, u8, u8)> {
    groups_of(view)
        .iter()
        .filter(|group| names.iter().any(|n| n.eq_ignore_ascii_case(&group.name)))
        .map(|group| {
            let effective = group_score(group);
            let weekly = group.weekly.map(bucket_pct).unwrap_or(effective);
            let five = group.five.map(bucket_pct).unwrap_or(effective);
            (effective, weekly, five)
        })
        .max()
}

pub fn sort_view_refs(views: &mut [&AccountView], sort: SortBy, order: SortOrder) {
    match sort {
        SortBy::Default => match order {
            SortOrder::Asc => views.sort_unstable_by_key(|v| v.number),
            SortOrder::Desc => views.sort_unstable_by_key(|v| Reverse(v.number)),
        },
        SortBy::Quota => {
            let names = visible_group_names(views);
            // Missing quotas sort last in either direction. Break ties by saved number.
            views.sort_by_cached_key(|v| {
                let rank = quota_rank(v, &names);
                let key = rank.map(|(a, b, c)| match order {
                    SortOrder::Asc => (a, b, c),
                    SortOrder::Desc => (100 - a, 100 - b, 100 - c),
                });
                (key.is_none(), key, v.number)
            });
        }
    }
}

fn bar(pct: u8, width: usize) -> String {
    let pct = pct.min(100);
    let filled_count = ((pct as f64 / 100.0) * width as f64).round() as usize;
    let filled = "▰".repeat(filled_count);
    let empty = "▱".repeat(width.saturating_sub(filled_count));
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
        Some(domain) => format!("ACCOUNT ({domain})"),
        None => "ACCOUNT".into(),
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

fn has_five_bucket(views: &[&AccountView], group_name: &str) -> bool {
    views
        .iter()
        .any(|v| find_group(v, group_name).is_some_and(|g| g.weekly.is_some() && g.five.is_some()))
}

fn weekly_width(views: &[&AccountView], group_name: &str) -> usize {
    views
        .iter()
        .map(|v| util::visible_width(&primary_cell(find_group(v, group_name).as_ref())))
        .max()
        .unwrap_or(0)
        .max(6)
}

fn table_width(views: &[&AccountView]) -> usize {
    let names = visible_group_names(views);
    let groups = if names.is_empty() {
        0
    } else if names.len() == 1 {
        weekly_width(views, &names[0])
            + if has_five_bucket(views, &names[0]) {
                16
            } else {
                0
            }
    } else {
        names.len() * (2 + TABLE_CELL) + names.len() - 1
    };
    let age_width = views
        .iter()
        .map(|v| util::visible_width(&cache_age(v)))
        .max()
        .unwrap_or(0);
    age_width + 9 + account_width(views, common_domain(views).as_deref()) + groups
}

pub fn visible_group_names(views: &[&AccountView]) -> Vec<String> {
    let mut counts: Vec<(String, usize, usize)> = Vec::new();
    let mut total = 0;
    for quota in views.iter().filter_map(|v| v.quota.as_ref()) {
        total += 1;
        for group in quota.groups.iter().filter(|g| !g.buckets.is_empty()) {
            let name = group_short(&group.name);
            if let Some((_, count, last)) = counts
                .iter_mut()
                .find(|(n, _, _)| n.eq_ignore_ascii_case(&name))
            {
                if *last != total {
                    *count += 1;
                    *last = total;
                }
            } else {
                counts.push((name, 1, total));
            }
        }
    }
    let show_all = counts.iter().all(|(_, count, _)| count * 2 < total);
    counts
        .into_iter()
        .filter(|(_, count, _)| show_all || count * 2 >= total)
        .map(|(name, _, _)| name)
        .collect()
}

fn cache_age(view: &AccountView) -> String {
    if !view.refreshing
        && view.error.is_some()
        && view.quota.is_some()
        && let Some(ts) = view.fetched_at
    {
        return format!(
            "  (cached {} ago)",
            fmt_dur(util::now_ts().saturating_sub(ts))
        )
        .dimmed();
    }
    String::new()
}

fn format_reset_dot(bucket: &QuotaBucket) -> String {
    let pct = bucket_pct(bucket);
    if pct >= 100 || reset_secs(bucket).is_none() {
        return String::new();
    }
    let dur = reset_short_design(bucket);
    let dur = if pct == 0 { dur.red() } else { dur.dimmed() };
    format!(" {} {dur}", "·".dimmed())
}

fn primary_cell(group: Option<&GroupInfo<'_>>) -> String {
    let Some(group) = group else {
        return "—".dimmed();
    };
    let primary = group
        .weekly
        .or(group.five)
        .or_else(|| group.extras.first().copied());
    let pct = primary.map(bucket_pct).unwrap_or(100);
    let pct_text = level_text(&format!("{pct:>3}%"), Level::from_pct(pct));
    let reset = primary.map(format_reset_dot).unwrap_or_default();
    format!("{} {pct_text}{reset}", bar(pct, 10))
}

fn five_cell(group: Option<&GroupInfo<'_>>) -> String {
    let Some(group) = group else {
        return String::new();
    };
    if group.weekly.is_none() {
        return String::new();
    }
    let Some(five) = group.five else {
        return String::new();
    };
    let pct = bucket_pct(five);
    let pct_text = level_text(&format!("{pct}%"), Level::from_pct(pct));
    let reset = format_reset_dot(five);
    format!("{pct_text}{reset}")
}

fn table_cell(group: Option<&GroupInfo<'_>>) -> String {
    let base = primary_cell(group);
    let five = five_cell(group);
    if five.is_empty() {
        util::pad_visible(&base, TABLE_CELL)
    } else {
        util::pad_visible(&format!("{base}  {five}"), TABLE_CELL)
    }
}

const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

fn status_marker(active: bool, refreshing: bool, spinner_frame: usize) -> String {
    if refreshing {
        let glyph = SPINNER_FRAMES[spinner_frame % SPINNER_FRAMES.len()];
        if active {
            glyph.green().bold()
        } else {
            glyph.dimmed()
        }
    } else if active {
        "●".green().bold()
    } else {
        "○".dimmed()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ViewOptions {
    pub sort: SortBy,
    pub order: SortOrder,
    pub spinner_frame: usize,
}

impl Default for ViewOptions {
    fn default() -> Self {
        Self {
            sort: SortBy::Default,
            order: SortOrder::Asc,
            spinner_frame: 0,
        }
    }
}

fn table_lines(shown: &[&AccountView], spinner_frame: usize) -> Vec<String> {
    let common = common_domain(shown);
    let ew = account_width(shown, common.as_deref());
    let names = visible_group_names(shown);
    let header_label = util::truncate_display(&account_header(common.as_deref()), ew);

    let has_status_col = shown.iter().any(|v| v.error.is_some());
    let header_status_pad = if has_status_col { "  " } else { "" };
    let mut header = format!(
        "  {:>2}  {}{header_status_pad}    ",
        "#",
        util::pad_display(&header_label, ew)
    )
    .dimmed();
    let ww = if names.len() == 1 {
        weekly_width(shown, &names[0])
    } else {
        0
    };
    let show_five = names.len() == 1 && has_five_bucket(shown, &names[0]);
    if names.len() == 1 {
        if show_five {
            header.push_str(&format!(
                "{}    {}",
                util::pad_display("WEEKLY", ww).bold(),
                "5H".bold()
            ));
        } else {
            header.push_str(&util::pad_display("WEEKLY", ww).bold());
        }
    } else {
        for (index, name) in names.iter().enumerate() {
            if index > 0 {
                header.push_str("  ");
            }
            header.push_str(&util::pad_display(&name.to_ascii_uppercase(), TABLE_CELL).bold());
        }
    }

    let mut body = Vec::new();
    for view in shown {
        let number = view.number;
        let marker = status_marker(view.active, view.refreshing, spinner_frame);
        let num = util::pad_left_visible(&number.to_string(), 2).dimmed();
        let label = util::truncate_display(&account_text(view, common.as_deref()), ew);
        let email = util::pad_display(&label, ew);
        let email = if view.active { email.bold() } else { email };
        let status_mark = if view.error.is_some() {
            " !".red().bold()
        } else if has_status_col {
            "  ".to_string()
        } else {
            String::new()
        };
        let head = format!("{marker} {num}  {email}{status_mark}    ");

        if view.refreshing && view.quota.is_none() {
            body.push(format!("{head}{}", "refreshing...".dimmed()));
            continue;
        }

        if let Some(error) = view.error.as_ref().filter(|_| view.quota.is_none()) {
            body.push(format!(
                "{head}{}  {}",
                util::truncate_display(error, 40).red(),
                "→ ag add".dimmed()
            ));
            continue;
        }

        let mut row = head;
        if names.len() == 1 {
            let group = find_group(view, &names[0]);
            let weekly = primary_cell(group.as_ref());
            let five = if show_five {
                five_cell(group.as_ref())
            } else {
                String::new()
            };
            if five.is_empty() {
                row.push_str(&weekly);
            } else {
                row.push_str(&format!("{}    {five}", util::pad_visible(&weekly, ww)));
            }
        } else {
            for (group_index, name) in names.iter().enumerate() {
                if group_index > 0 {
                    row.push_str("  ");
                }
                let group = find_group(view, name);
                row.push_str(&table_cell(group.as_ref()));
            }
        }
        row.push_str(&cache_age(view));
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
        fmt_dur(secs)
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

fn compact_lines(shown: &[&AccountView], show_header: bool, spinner_frame: usize) -> Vec<String> {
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
        let marker = status_marker(view.active, view.refreshing, spinner_frame);
        let label = util::truncate_display(&account_text(view, common.as_deref()), ew);
        let email = util::pad_display(&label, ew);
        let email = if view.active { email.bold() } else { email };
        let num = util::pad_left_visible(&view.number.to_string(), 2).dimmed();
        let mut line = format!("{marker} {num}  {email}  ");
        if view.refreshing && view.quota.is_none() {
            if one_group {
                line.push_str(&format!("{} ", "│".dimmed()));
            }
            line.push_str(&"refreshing...".dimmed());
        } else if let Some(error) = view.error.as_ref().filter(|_| view.quota.is_none()) {
            if one_group {
                line.push_str(&format!("{} ", "│".dimmed()));
            }
            line.push_str(&format!(
                "{} {}",
                "✗".red().bold(),
                util::truncate_display(error, 40).red()
            ));
        } else {
            if view.refreshing {
                line.push_str(&format!("{} ", "…".dimmed()));
            } else if view.error.is_some() {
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
        line.push_str(&cache_age(view));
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

pub fn dashboard_lines(views: &[AccountView], options: ViewOptions) -> Vec<String> {
    let mut visible: Vec<&AccountView> = views.iter().collect();
    sort_view_refs(&mut visible, options.sort, options.order);
    let mut lines = Vec::new();
    if views.is_empty() {
        lines.push(format!("  {}", "No saved accounts.".yellow()));
        lines.push(format!("  {}  {}", "Add one:".dimmed(), "ag add".bold()));
    } else if table_width(&visible) > terminal_width() {
        lines.extend(compact_lines(
            &visible,
            visible.len() > 1,
            options.spinner_frame,
        ));
    } else {
        lines.extend(table_lines(&visible, options.spinner_frame));
    }
    lines
}

pub fn print_dashboard(views: &[AccountView], options: ViewOptions) {
    for line in dashboard_lines(views, options) {
        println!("{line}");
    }
}

pub fn print_switch(outcome: &SwitchOutcome) {
    if outcome.already_active {
        ui::status(
            ui::Level::Ok,
            format!("{} already active", outcome.email.bold()),
        );
        return;
    }
    let note = if !outcome.app_was_running {
        "applies on next launch"
    } else if outcome.hot_swap {
        if outcome.ui_reloaded {
            "window refreshed"
        } else {
            "switched in place"
        }
    } else if outcome.restarted {
        "LS restarted"
    } else {
        "keyring updated"
    };
    ui::status(
        ui::Level::Ok,
        format!(
            "{} {} {}",
            outcome.email.bold(),
            "·".dimmed(),
            format!("{:.1}s", outcome.duration_ms as f64 / 1000.0).dimmed()
        ),
    );
    ui::hint(note);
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

pub fn terminal_height() -> Option<usize> {
    #[cfg(unix)]
    {
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut size) };
        if rc == 0 && size.ws_row > 0 {
            return Some(size.ws_row as usize);
        }
    }
    None
}

/// Truncate an in-progress live frame so it fits inside `max_lines` (keeping
/// header, top rows, and a "+N more" note). This ensures ANSI cursor-up redraws
/// never overflow the terminal viewport into scrollback.
pub fn fit_live_frame(lines: Vec<String>, max_lines: usize) -> Vec<String> {
    if lines.len() <= max_lines || max_lines < 4 {
        return lines;
    }
    // Keep as many top lines as fit, leaving 1 line for the "+N more" note.
    let keep_top = max_lines - 1;
    let hidden = lines.len().saturating_sub(keep_top);
    let mut out = Vec::with_capacity(max_lines);
    out.extend_from_slice(&lines[..keep_top]);
    out.push(format!(
        "  {}",
        format!("… +{hidden} more accounts").dimmed()
    ));
    out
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
    fn sort_by_quota_desc_and_asc() {
        let views = [
            view(1, "mid@example.com", 0.5),
            view(2, "high@example.com", 0.95),
            view(3, "low@example.com", 0.1),
            AccountView {
                number: 4,
                email: "none@example.com".into(),
                ..AccountView::default()
            },
        ];

        let mut refs: Vec<&AccountView> = views.iter().collect();
        sort_view_refs(&mut refs, SortBy::Quota, SortOrder::Desc);
        let desc: Vec<&str> = refs.iter().map(|v| v.email.as_str()).collect();
        assert_eq!(
            desc,
            vec![
                "high@example.com",
                "mid@example.com",
                "low@example.com",
                "none@example.com"
            ]
        );

        sort_view_refs(&mut refs, SortBy::Quota, SortOrder::Asc);
        let asc: Vec<&str> = refs.iter().map(|v| v.email.as_str()).collect();
        assert_eq!(
            asc,
            vec![
                "low@example.com",
                "mid@example.com",
                "high@example.com",
                "none@example.com"
            ]
        );
    }

    #[test]
    fn common_domain_is_shown_once_in_the_header() {
        let views = [
            view(1, "alice@gmail.com", 0.5),
            view(2, "bob@gmail.com", 0.5),
            view(3, "carol@other.example", 0.5),
        ];
        let visible: Vec<&AccountView> = views.iter().collect();
        let text = table_lines(&visible, 0).join("\n");
        assert!(text.contains("ACCOUNT (gmail.com)"));
        assert!(text.contains("alice"));
        assert!(text.contains("carol@other.example"));
        assert!(!text.contains("alice@gmail.com"));
    }

    #[test]
    fn sparse_groups_are_hidden() {
        let views = vec![
            view(1, "alice@gmail.com", 0.5),
            view(2, "bob@gmail.com", 0.5),
            view_groups(
                3,
                "carol@gmail.com",
                &[("Gemini", 0.5), ("Claude and GPT models", 0.5)],
            ),
        ];
        let visible: Vec<&AccountView> = views.iter().collect();
        assert_eq!(visible_group_names(&visible), vec!["Gemini"]);
        let text = dashboard_lines(&views, ViewOptions::default()).join("\n");
        assert!(!text.contains("CLAUDE/GPT"));
        assert!(text.contains("WEEKLY"));
        assert!(!text.contains("app up"));
    }

    #[test]
    fn refreshing_row_shows_optimistic_placeholder() {
        util::set_color_enabled(false);
        let views = [
            view(1, "cached@example.com", 0.8),
            AccountView {
                number: 2,
                email: "loading@example.com".into(),
                refreshing: true,
                ..AccountView::default()
            },
        ];
        let visible: Vec<&AccountView> = views.iter().collect();
        let text = table_lines(&visible, 0).join("\n");
        assert!(text.contains("cached"));
        assert!(text.contains("80%"));
        assert!(text.contains("loading"));
        assert!(text.contains("refreshing..."));
    }

    #[test]
    fn compact_numbers_align_past_nine() {
        util::set_color_enabled(false);
        let views: Vec<AccountView> = (1..=11)
            .map(|number| view(number, &format!("user{number}@example.com"), 0.5))
            .collect();
        let visible: Vec<&AccountView> = views.iter().collect();
        let lines = compact_lines(&visible, false, 0);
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
            util::format_rfc3339(util::now_ts() + 4 * 86_400 + 3_600, 0),
        );
        let visible: Vec<&AccountView> = views.iter().collect();
        let text = compact_lines(&visible, true, 0).join("\n");
        assert!(text.contains("ACCOUNT (gmail.com)"));
        assert!(text.contains("│ Gemini"));
        assert_eq!(text.matches("Gemini").count(), 1);
        assert!(text.contains("0% 4d"));
    }

    #[test]
    fn table_resets_show_time_beside_matching_quota() {
        util::set_color_enabled(false);
        let mut views = vec![view(1, "alice@gmail.com", 0.0)];
        set_reset(
            &mut views,
            util::format_rfc3339(util::now_ts() + 4 * 86_400 + 3_600 + 1_800, 0),
        );
        let visible: Vec<&AccountView> = views.iter().collect();
        let text = table_lines(&visible, 0).join("\n");
        assert!(text.contains("0% · 4d 1h"));
        assert!(!text.contains("wk in"));
        assert!(!text.contains('↻'));

        let wk_reset = util::format_rfc3339(util::now_ts() + 3 * 86_400 + 23 * 3_600, 0);
        let five_reset = util::format_rfc3339(util::now_ts() + 12 * 60 + 30, 0);
        let pro_partial = AccountView {
            number: 2,
            email: "bob@gmail.com".into(),
            quota: Some(QuotaData {
                groups: vec![QuotaGroup {
                    name: "Gemini".into(),
                    description: None,
                    buckets: vec![
                        QuotaBucket {
                            id: "weekly".into(),
                            name: "Weekly".into(),
                            window: Some("weekly".into()),
                            remaining: 0.75,
                            reset_time: Some(wk_reset),
                        },
                        QuotaBucket {
                            id: "five".into(),
                            name: "5-hour".into(),
                            window: Some("5h".into()),
                            remaining: 0.90,
                            reset_time: Some(five_reset),
                        },
                    ],
                }],
            }),
            ..AccountView::default()
        };
        let pro_views = [pro_partial];
        let pro_visible: Vec<&AccountView> = pro_views.iter().collect();
        let pro_text = table_lines(&pro_visible, 0).join("\n");
        assert!(pro_text.contains("WEEKLY"));
        assert!(pro_text.contains("5H"));
        assert!(pro_text.contains("75% · 3d 2"));
        assert!(pro_text.contains("90% · 12m"));
    }

    #[test]
    fn error_status_column_keeps_usage_aligned() {
        util::set_color_enabled(false);
        let mut v1 = view(1, "alice@gmail.com", 0.8);
        v1.error = Some("stale".into());
        let v2 = view(2, "bob@gmail.com", 0.9);
        let views = [v1, v2];
        let visible: Vec<&AccountView> = views.iter().collect();
        let lines = table_lines(&visible, 0);
        let hdr_col = util::visible_width(&lines[0][..lines[0].find("WEEKLY").unwrap()]);
        let row1_col = util::visible_width(&lines[2][..lines[2].find('▰').unwrap()]);
        let row2_col = util::visible_width(&lines[3][..lines[3].find('▰').unwrap()]);
        assert_eq!(hdr_col, row1_col);
        assert_eq!(row1_col, row2_col);
    }

    #[test]
    fn fit_live_frame_caps_tall_output() {
        util::set_color_enabled(false);
        let lines: Vec<String> = (0..32).map(|i| format!("line {i}")).collect();
        let fitted = fit_live_frame(lines, 20);
        assert_eq!(fitted.len(), 20);
        assert_eq!(fitted[0], "line 0");
        assert_eq!(fitted[18], "line 18");
        assert!(fitted[19].contains("+13 more accounts"));
    }

    #[test]
    fn five_column_aligns_across_different_weekly_reset_widths() {
        util::set_color_enabled(false);
        let now = util::now_ts();
        let make =
            |number: usize, email: &str, weekly_pct: f64, weekly_secs: i64, five_pct: f64| {
                AccountView {
                    number,
                    email: email.into(),
                    quota: Some(QuotaData {
                        groups: vec![QuotaGroup {
                            name: "Gemini".into(),
                            description: None,
                            buckets: vec![
                                QuotaBucket {
                                    id: "weekly".into(),
                                    name: "Weekly".into(),
                                    window: Some("weekly".into()),
                                    remaining: weekly_pct,
                                    reset_time: Some(util::format_rfc3339(now + weekly_secs, 0)),
                                },
                                QuotaBucket {
                                    id: "5h".into(),
                                    name: "5H".into(),
                                    window: Some("5h".into()),
                                    remaining: five_pct,
                                    reset_time: Some(util::format_rfc3339(
                                        now + 4 * 3_600 + 14 * 60,
                                        0,
                                    )),
                                },
                            ],
                        }],
                    }),
                    ..AccountView::default()
                }
            };
        let views = [
            make(1, "alice@gmail.com", 0.05, 20 * 3_600 + 41 * 60, 0.98),
            make(2, "bob@gmail.com", 0.30, 5 * 86_400, 0.87),
        ];
        let visible: Vec<&AccountView> = views.iter().collect();
        let lines = table_lines(&visible, 0);
        let col =
            |line: &str, needle: &str| util::visible_width(&line[..line.find(needle).unwrap()]);
        let col_header = col(&lines[0], "5H");
        let col_row1 = col(&lines[2], "98%");
        let col_row2 = col(&lines[3], "87%");
        assert_eq!(col_header, col_row1);
        assert_eq!(col_header, col_row2);
    }

    #[test]
    fn hidden_quota_does_not_change_sort_order() {
        let views = [
            view_groups(1, "a@example.com", &[("Gemini", 0.01), ("Claude", 1.0)]),
            view(2, "b@example.com", 0.95),
            view(3, "c@example.com", 0.5),
        ];
        let mut refs: Vec<_> = views.iter().collect();
        sort_view_refs(&mut refs, SortBy::Quota, SortOrder::Desc);
        assert_eq!(refs.iter().map(|v| v.number).collect::<Vec<_>>(), [2, 3, 1]);
        sort_view_refs(&mut refs, SortBy::Quota, SortOrder::Asc);
        assert_eq!(refs[0].number, 1);
    }

    #[test]
    fn disjoint_groups_still_display_quota() {
        let views = [
            view_groups(1, "a@example.com", &[("Gemini", 0.01)]),
            view_groups(2, "b@example.com", &[("Other", 0.95)]),
            view_groups(3, "c@example.com", &[("Third", 0.5)]),
        ];
        let refs: Vec<_> = views.iter().collect();
        assert_eq!(visible_group_names(&refs).len(), 3);
        for lines in [table_lines(&refs, 0), compact_lines(&refs, true, 0)] {
            let text = lines.join(
                "
",
            );
            for pct in ["1%", "95%", "50%"] {
                assert!(text.contains(pct), "{text}");
            }
        }
    }

    #[test]
    fn failed_refresh_shows_age_and_short_durations_use_seconds() {
        assert_eq!(fmt_dur(42), "42s");
        assert_eq!(fmt_dur(60), "1m");
        let mut v = view(1, "a@example.com", 0.4);
        v.fetched_at = Some(util::now_ts() - 125);
        assert!(cache_age(&v).is_empty());
        v.error = Some("offline".into());
        for lines in [table_lines(&[&v], 0), compact_lines(&[&v], false, 0)] {
            assert!(
                lines
                    .join(
                        "
"
                    )
                    .contains("cached 2m ago")
            );
        }
    }
}
