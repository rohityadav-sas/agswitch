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

const MODEL_MIN: &str = "Model min";

fn group_short(group: &QuotaGroup) -> String {
    let name = &group.name;
    if group.model_only() {
        return MODEL_MIN.into();
    }
    let lower = name.to_lowercase();
    if lower.starts_with("gemini") {
        "Gemini".into()
    } else if lower.contains("claude") {
        "Claude/GPT".into()
    } else {
        name.to_string()
    }
}

type GroupCache<'a> = std::collections::HashMap<usize, Vec<GroupInfo<'a>>>;

/// Per-frame cache of `groups_of` per view, keyed by saved account number.
/// Built once per dashboard render; the row builders previously rebuilt
/// (and re-allocated) group info 5–10× per view per frame.
fn build_group_cache<'a>(views: &[&'a AccountView]) -> GroupCache<'a> {
    views
        .iter()
        .map(|view| (view.number, groups_of(view)))
        .collect()
}

fn find_group_cached<'c, 'a>(
    cache: &'c GroupCache<'a>,
    view: &AccountView,
    name: &str,
) -> Option<&'c GroupInfo<'a>> {
    cache
        .get(&view.number)
        .and_then(|groups| groups.iter().find(|g| g.name.eq_ignore_ascii_case(name)))
}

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

fn group_info(group: &QuotaGroup) -> GroupInfo<'_> {
    let mut weekly = None;
    let mut five = None;
    let mut extras = Vec::new();
    for bucket in &group.buckets {
        match bucket.period() {
            Some("weekly") => weekly = Some(bucket),
            Some("5h") => five = Some(bucket),
            _ => extras.push(bucket),
        }
    }
    GroupInfo {
        name: group_short(group),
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

fn primary_bucket<'a>(group: &GroupInfo<'a>) -> Option<&'a QuotaBucket> {
    group.weekly.or(group.five).or_else(|| {
        group
            .extras
            .iter()
            .copied()
            .min_by(|a, b| a.remaining.total_cmp(&b.remaining))
    })
}

fn group_score(group: &GroupInfo<'_>) -> u8 {
    // Rank by the windows the table actually displays (weekly + 5H). Extra
    // buckets must not drag an otherwise healthy account to rank 0.
    group
        .weekly
        .into_iter()
        .chain(group.five)
        .map(bucket_pct)
        .min()
        .or_else(|| primary_bucket(group).map(bucket_pct))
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
    // Deterministic tie-break (count desc, then domain asc): `max_by_key`
    // would otherwise flip the header between frames as view order changes.
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    counts
        .into_iter()
        .find(|(_, count)| *count >= 2)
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

fn has_five_bucket(views: &[&AccountView], group_name: &str, cache: &GroupCache<'_>) -> bool {
    views
        .iter()
        .any(|v| find_group_cached(cache, v, group_name).is_some_and(|g| g.five.is_some()))
}

fn weekly_width(views: &[&AccountView], group_name: &str, cache: &GroupCache<'_>) -> usize {
    views
        .iter()
        .map(|v| util::visible_width(&primary_cell(find_group_cached(cache, v, group_name))))
        .max()
        .unwrap_or(0)
        .max(6)
}

pub fn visible_group_names(views: &[&AccountView]) -> Vec<String> {
    let mut counts: Vec<(String, usize, usize)> = Vec::new();
    let mut total = 0;
    for quota in views.iter().filter_map(|v| v.quota.as_ref()) {
        total += 1;
        for group in quota.groups.iter().filter(|g| !g.buckets.is_empty()) {
            let name = group_short(group);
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
    // Keep every group of accounts that would otherwise have no visible
    // quota. Compare against the original majority, independent of row order.
    let mut required = Vec::new();
    for view in views {
        let groups = groups_of(view);
        if !groups.iter().any(|g| {
            counts
                .iter()
                .any(|(name, count, _)| *count * 2 >= total && name.eq_ignore_ascii_case(&g.name))
        }) {
            required.extend(groups.into_iter().map(|g| g.name));
        }
    }
    let mut shown: Vec<(String, usize)> = counts
        .into_iter()
        .filter(|(name, count, _)| {
            count * 2 >= total || required.iter().any(|n| n.eq_ignore_ascii_case(name))
        })
        .map(|(name, count, _)| (name, count))
        .collect();
    // Stable column order across live frames: frequency desc, then name.
    // (First-seen order flips columns as sorted quotas change mid-refresh.)
    shown.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()))
    });
    shown.into_iter().map(|(name, _)| name).collect()
}

fn cache_age(view: &AccountView) -> String {
    if !view.refreshing
        && view.quota.is_some()
        && let Some(error) = &view.error
        && (view.reauth_required || error.starts_with("token refresh failed:"))
    {
        return format!("  ({})", util::truncate_display(error, 72)).red();
    }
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
    if pct >= 100 {
        return String::new();
    }
    // Parse the timestamp once (this runs per bucket per redraw tick).
    let Some(secs) = reset_secs(bucket) else {
        return String::new();
    };
    let dur = fmt_dur(secs);
    let dur = if pct == 0 { dur.red() } else { dur.dimmed() };
    format!(" {} {dur}", "·".dimmed())
}

fn primary_cell(group: Option<&GroupInfo<'_>>) -> String {
    let Some(group) = group else {
        return "—".dimmed();
    };
    if group.weekly.is_none() && group.five.is_some() {
        return "—".dimmed();
    }
    let primary = primary_bucket(group);
    let pct = primary.map(bucket_pct).unwrap_or(100);
    let pct_text = level_text(&format!("{pct:>3}%"), Level::from_pct(pct));
    let reset = primary.map(format_reset_dot).unwrap_or_default();
    format!("{} {pct_text}{reset}", bar(pct, 10))
}

fn five_cell(group: Option<&GroupInfo<'_>>) -> String {
    let Some(group) = group else {
        return String::new();
    };
    let Some(five) = group.five else {
        return String::new();
    };
    let pct = bucket_pct(five);
    let pct_text = level_text(&format!("{pct}%"), Level::from_pct(pct));
    let reset = format_reset_dot(five);
    format!("{pct_text}{reset}")
}

fn cell_content(group: Option<&GroupInfo<'_>>) -> String {
    let base = primary_cell(group);
    let five = five_cell(group);
    if group.is_some_and(|g| g.weekly.is_some()) {
        if five.is_empty() {
            format!("{base} wk")
        } else {
            format!("{base} wk  {five} 5h")
        }
    } else if !five.is_empty() {
        format!("{five} 5h")
    } else {
        base
    }
}

fn status_marker(active: bool, refreshing: bool, spinner_frame: usize) -> String {
    if refreshing {
        let glyph = ui::SPINNER_FRAMES[spinner_frame % ui::SPINNER_FRAMES.len()];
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

fn table_lines(
    shown: &[&AccountView],
    spinner_frame: usize,
    cache: &GroupCache<'_>,
) -> Vec<String> {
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
        weekly_width(shown, &names[0], cache)
    } else {
        0
    };
    let show_five = names.len() == 1 && has_five_bucket(shown, &names[0], cache);
    // Multi-group columns size to their widest actual cell (a fixed cell
    // width misaligns columns whenever reset suffixes differ in length).
    let col_widths: Vec<usize> = if names.len() > 1 {
        names
            .iter()
            .map(|name| {
                let header_width = util::visible_width(&name.to_ascii_uppercase());
                let widest = shown
                    .iter()
                    .map(|v| util::visible_width(&cell_content(find_group_cached(cache, v, name))))
                    .max()
                    .unwrap_or(0);
                header_width.max(widest)
            })
            .collect()
    } else {
        Vec::new()
    };
    if names.len() == 1 {
        if show_five {
            header.push_str(&format!(
                "{}    {}",
                util::pad_display("WEEKLY", ww).bold(),
                "5H".bold()
            ));
        } else {
            let label = if names[0] == MODEL_MIN {
                "MODEL MIN"
            } else if shown
                .iter()
                .filter_map(|v| find_group_cached(cache, v, &names[0]))
                .all(|g| g.weekly.is_some())
            {
                "WEEKLY"
            } else {
                "REMAINING"
            };
            header.push_str(&util::pad_display(label, ww).bold());
        }
    } else {
        for (index, name) in names.iter().enumerate() {
            if index > 0 {
                header.push_str("  ");
            }
            header
                .push_str(&util::pad_display(&name.to_ascii_uppercase(), col_widths[index]).bold());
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
            let group = find_group_cached(cache, view, &names[0]);
            let weekly = primary_cell(group);
            let five = if show_five {
                let five = five_cell(group);
                if five.is_empty() {
                    "—".dimmed()
                } else {
                    five
                }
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
                let group = find_group_cached(cache, view, name);
                row.push_str(&util::pad_visible(
                    &cell_content(group),
                    col_widths[group_index],
                ));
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
    if let (Some(weekly), Some(five)) = (group.weekly, group.five) {
        let wk = bucket_pct(weekly);
        let h = bucket_pct(five);
        let values = format!(
            "{} wk {} 5h",
            level_text(&format!("{wk}%"), Level::from_pct(wk)),
            level_text(&format!("{h}%"), Level::from_pct(h))
        );
        cell = if with_name {
            format!("{} {values}", group.name.dimmed())
        } else {
            values
        };
    }
    if group.weekly.is_none() && group.five.is_some() {
        cell.push_str(" 5h");
    } else if group.weekly.is_some() && group.five.is_none() {
        cell.push_str(" wk");
    }
    if pct == 0
        && let Some(reset) = zero_reset(group)
    {
        cell.push_str(&format!(" {}", reset.dimmed()));
    }
    cell
}

fn compact_lines(
    shown: &[&AccountView],
    show_header: bool,
    spinner_frame: usize,
    cache: &GroupCache<'_>,
) -> Vec<String> {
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
                let Some(group) = find_group_cached(cache, view, name) else {
                    continue;
                };
                cells.push(compact_cell(group, !one_group));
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
    let cache = build_group_cache(&visible);
    let mut lines = Vec::new();
    if views.is_empty() {
        lines.push(format!("  {}", "No saved accounts.".yellow()));
        lines.push(format!("  {}  {}", "Add one:".dimmed(), "ag add".bold()));
        return lines;
    }
    // Decide table vs compact from the *actual* rendered widths, not an
    // estimate: a wrong estimate lets a line wrap, which desynchronizes the
    // cursor-up redraw and makes the frame drift every tick.
    let term_width = terminal_width();
    let table = table_lines(&visible, options.spinner_frame, &cache);
    let widest = table
        .iter()
        .map(|line| util::visible_width(line))
        .max()
        .unwrap_or(0);
    if widest > term_width {
        lines.extend(compact_lines(
            &visible,
            visible.len() > 1,
            options.spinner_frame,
            &cache,
        ));
    } else {
        lines.extend(table);
    }
    // Final safety net (ultra-narrow terminals): hard-truncate any line
    // that still exceeds the terminal so nothing ever wraps.
    lines
        .into_iter()
        .map(|line| truncate_visible(&line, term_width))
        .collect()
}

/// ANSI-aware truncation to a visible width. Escape sequences are copied
/// through without counting; a reset is appended when anything was cut.
fn truncate_visible(line: &str, max_width: usize) -> String {
    use unicode_width::UnicodeWidthChar;
    if util::visible_width(line) <= max_width {
        return line.to_string();
    }
    let mut out = String::new();
    let mut width = 0usize;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            out.push(ch);
            if chars.peek() == Some(&'[') {
                out.push(chars.next().unwrap());
                for c in chars.by_ref() {
                    out.push(c);
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        let w = ch.width().unwrap_or(0);
        if width + w > max_width {
            break;
        }
        out.push(ch);
        width += w;
    }
    out.push_str("\x1b[0m");
    out
}

pub fn print_dashboard(views: &[AccountView], options: ViewOptions) {
    use std::io::Write;
    let mut stdout = std::io::stdout().lock();
    for line in dashboard_lines(views, options) {
        // Locked writes that ignore output errors instead of panicking.
        let _ = writeln!(stdout, "{line}");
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
    let note = if outcome.ide_running && !outcome.app_was_running {
        "IDE account verified"
    } else if !outcome.app_was_running {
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
    #[cfg(windows)]
    use crate::windows::console_size as ioctl_size;
    #[cfg(unix)]
    fn ioctl_size() -> Option<(usize, usize)> {
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut size) };
        if rc == 0 && size.ws_col > 0 {
            return Some((size.ws_col as usize, size.ws_row as usize));
        }
        None
    }
    if let Some((cols, _)) = ioctl_size() {
        return cols.clamp(40, 200);
    }
    // No tty (piped through a pager): honor COLUMNS, else a sane default.
    std::env::var("COLUMNS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|cols| *cols > 0)
        .map(|cols| cols.clamp(40, 200))
        .unwrap_or(100)
}

pub fn terminal_height() -> Option<usize> {
    #[cfg(windows)]
    if let Some((_, rows)) = crate::windows::console_size() {
        return Some(rows);
    }
    #[cfg(unix)]
    {
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut size) };
        if rc == 0 && size.ws_row > 0 {
            return Some(size.ws_row as usize);
        }
    }
    std::env::var("LINES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|rows| *rows > 0)
}

/// Truncate an in-progress live frame so it fits inside `max_lines` (keeping
/// header, top rows, and a "+N more" note). This ensures ANSI cursor-up redraws
/// never overflow the terminal viewport into scrollback.
pub fn fit_live_frame(lines: Vec<String>, max_lines: usize) -> Vec<String> {
    if lines.len() <= max_lines {
        return lines;
    }
    if max_lines == 0 {
        return Vec::new();
    }
    if max_lines < 4 {
        // Tiny panes still get a fitted frame (returning the full frame
        // would scroll into scrollback on every 80 ms tick). Keep the
        // header (and first row when there is room) plus a hidden-count note.
        if max_lines == 1 {
            return vec![lines[0].clone()];
        }
        let shown_content = max_lines - 1;
        let hidden = lines.len().saturating_sub(shown_content);
        let note = format!("  {}", format!("… +{hidden} more accounts").dimmed());
        let mut out: Vec<String> = lines[..shown_content].to_vec();
        out.push(note);
        return out;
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
        let text = table_lines(&visible, 0, &build_group_cache(&visible)).join("\n");
        assert!(text.contains("ACCOUNT (gmail.com)"));
        assert!(text.contains("alice"));
        assert!(text.contains("carol@other.example"));
        assert!(!text.contains("alice@gmail.com"));
    }

    #[test]
    fn ide_weekly_survives_a_majority_of_model_only_responses() {
        let mut model = view(1, "a@test.dev", 1.0);
        model.quota = Some(
            QuotaData::from_api(&serde_json::json!({"groups":[{
                "displayName":"All Models", "buckets":[
                    {"bucketId":"carbon","remainingFraction":1.0},
                    {"bucketId":"hydrogen","remainingFraction":0.65}
                ]
            }]}))
            .unwrap(),
        );
        let mut other = model.clone();
        other.number = 2;
        let weekly = view_groups(3, "c@test.dev", &[("Gemini", 0.9896464), ("Claude", 0.42)]);
        let refs = [&model, &other, &weekly];
        let cache = build_group_cache(&refs);
        let single = table_lines(&refs[..2], 0, &cache).join("\n");
        assert!(single.contains("MODEL MIN") && !single.contains("WEEKLY"));
        for lines in [
            table_lines(&refs, 0, &cache),
            compact_lines(&refs, true, 0, &cache),
        ] {
            let text = lines.join("\n");
            assert!(
                text.contains("42%")
                    && text.contains("99%")
                    && text.contains("65%")
                    && !text.contains("100%"),
                "{text}"
            );
        }
        assert_eq!(
            quota_rank(&model, &visible_group_names(&refs)).unwrap().0,
            65
        );
    }

    #[test]
    fn five_only_is_never_displayed_as_weekly() {
        let mut five = view(1, "five@test.dev", 0.37);
        five.quota = Some(QuotaData::from_api(&serde_json::json!({"groups":[{
            "displayName":"Gemini", "buckets":[{"bucketId":"gemini-5h","remainingFraction":0.37}]
        }]})).unwrap());
        let weekly = view(2, "week@test.dev", 0.93);
        let refs = [&five, &weekly];
        let cache = build_group_cache(&refs);
        let lines = table_lines(&refs, 0, &cache);
        assert!(
            lines[2].contains("—") && lines[2].ends_with("37%"),
            "{lines:?}"
        );
        assert_eq!(
            util::visible_width(lines[2].split("37%").next().unwrap()),
            util::visible_width(lines[0].split("5H").next().unwrap())
        );
        assert!(lines[3].contains("93%") && lines[3].ends_with("—"));
        let compact = compact_lines(&refs, true, 0, &cache).join("\n");
        assert!(compact.contains("37% 5h") && compact.contains("93% wk"));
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
        let text = table_lines(&visible, 0, &build_group_cache(&visible)).join("\n");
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
        let lines = compact_lines(&visible, false, 0, &build_group_cache(&visible));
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
        let text = compact_lines(&visible, true, 0, &build_group_cache(&visible)).join("\n");
        assert!(text.contains("ACCOUNT (gmail.com)"));
        assert!(text.contains("│ Gemini"));
        assert_eq!(text.matches("Gemini").count(), 1);
        assert!(text.contains("0% wk 4d"));
    }

    #[test]
    fn starter_weekly_quota_matches_ide_usage() {
        let mut views = vec![view(1, "starter@test.dev", 0.9896464)];
        set_reset(
            &mut views,
            util::format_rfc3339(util::now_ts() + 6 * 86400 + 37800, 0),
        );
        let visible: Vec<_> = views.iter().collect();
        let cache = build_group_cache(&visible);
        let table = table_lines(&visible, 0, &cache).join("\n");
        assert!(table.contains("99%") && table.contains("6d 10h"), "{table}");
        let compact = compact_lines(&visible, true, 0, &cache).join("\n");
        assert!(compact.contains("99%"), "{compact}");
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
        let text = table_lines(&visible, 0, &build_group_cache(&visible)).join("\n");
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
        let pro_text = table_lines(&pro_visible, 0, &build_group_cache(&pro_visible)).join("\n");
        assert!(pro_text.contains("WEEKLY"));
        assert!(pro_text.contains("5H"));
        assert!(pro_text.contains("75% · 3d 2"));
        assert!(pro_text.contains("90% · 12m"));
        let mixed = [&views[0], &pro_views[0]];
        let cache = build_group_cache(&mixed);
        assert!(table_lines(&mixed, 0, &cache)[2].contains("—"));
        let compact = compact_lines(&mixed, true, 0, &cache).join("\n");
        assert!(compact.contains("75% wk 90% 5h"), "{compact}");
    }

    #[test]
    fn error_status_column_keeps_usage_aligned() {
        util::set_color_enabled(false);
        let mut v1 = view(1, "alice@gmail.com", 0.8);
        v1.error = Some("stale".into());
        let v2 = view(2, "bob@gmail.com", 0.9);
        let views = [v1, v2];
        let visible: Vec<&AccountView> = views.iter().collect();
        let lines = table_lines(&visible, 0, &build_group_cache(&visible));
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
        let lines = table_lines(&visible, 0, &build_group_cache(&visible));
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
        for lines in [
            table_lines(&refs, 0, &build_group_cache(&refs)),
            compact_lines(&refs, true, 0, &build_group_cache(&refs)),
        ] {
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
        v.error = Some("token refresh failed: unauthorized_client".into());
        for lines in [
            table_lines(&[&v], 0, &build_group_cache(&[&v])),
            compact_lines(&[&v], false, 0, &build_group_cache(&[&v])),
        ] {
            assert!(lines.join(" ").contains("unauthorized_client"));
        }
        v.error = Some("offline".into());
        for lines in [
            table_lines(&[&v], 0, &build_group_cache(&[&v])),
            compact_lines(&[&v], false, 0, &build_group_cache(&[&v])),
        ] {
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
