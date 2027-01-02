mod accounts;
mod auth;
mod cdp;
mod http;
mod ide;
mod model;
mod onboarding;
mod quota;
mod render;
mod store;
mod transfer;
mod ui;
#[cfg(target_os = "linux")]
mod uninstall;
#[cfg(windows)]
#[path = "windows_uninstall.rs"]
mod uninstall;
mod update;
mod util;
#[cfg(windows)]
mod windows;

use anyhow::{Context, Result, bail};
use std::io::{self, IsTerminal, Write};

use accounts::SwitchTarget;
use model::{SortBy, SortOrder};
use util::Styled;

macro_rules! main_help {
    ($platform_commands:literal) => {
        concat!("\
Fast account switcher and quota viewer for Antigravity

Usage: ag [OPTIONS] [ACCOUNT]
       ag <COMMAND>

Commands:
  best    Switch to the account with the most usable quota
  repair  Sign in again to accounts with broken credentials
  next    Switch to the next account in order
  add     Add a Google account
  remove  Remove a saved account [aliases: rm]
  export  Save accounts to an encrypted file
  import  Merge accounts from an encrypted file
  update  Update ag to the latest release",
        $platform_commands,
        "

Arguments:
  [ACCOUNT]  Account to switch to: number, email, or unique email prefix

Options:
      --cached       Read only local account metadata and cached quotas
      --json         Print the account list as JSON
  -r, --refresh      Force refresh all quotas or a comma-separated account list
  -s, --sort [<BY>]  Sort order for listing (defaults to quota descending) [possible values: quota]
      --asc          Sort ascending
      --desc         Sort descending
  -h, --help         Print help
  -V, --version      Print version

Examples:
  ag                    list accounts (auto-refreshes after 1m)
  ag -r                 force refresh all quotas
  ag -r 1,4,7           refresh only selected accounts without switching
  ag best               switch to the highest usable quota
  ag repair             repair saved sign-ins in sequence
  ag --cached --json    read the last saved quota snapshot as JSON
  ag next --ready       switch to another account with available quota
  ag -s                 sort by highest available quota
  ag -s --asc           sort by lowest available quota
  ag 1                  switch to account 1
  ag rohit              switch by email prefix
  ag rohit@gmail.com    switch by email
  ag next               switch to the next account in order
  ag add                add a Google account
  ag add -m             automatically add more accounts (Ctrl+C to stop)
  ag remove 2           remove account 2 (alias: rm)
  ag update             update ag to the latest release")
    };
}

#[cfg(any(target_os = "linux", windows))]
const HELP_MAIN: &str = main_help!("\n  uninstall  Remove ag (use --purge to delete saved data)");
#[cfg(not(any(target_os = "linux", windows)))]
const HELP_MAIN: &str = main_help!("");

const HELP_BEST: &str = "Switch to the account with the most usable quota

Usage: ag best [-r|--refresh]

Refresh stale quotas first. Use -r to force a fresh check of all accounts.
Keep the active account on a tie.";

const HELP_REPAIR: &str = "Check saved accounts and repair broken sign-ins in sequence

Usage: ag repair

Sign in as the requested account in each browser tab. Press Ctrl+C to stop.";

const HELP_NEXT: &str = "\
Switch to the next account in order

Usage: ag next [OPTIONS]

Options:
      --ready        Skip accounts without usable cached quota or needing sign-in
  -s, --sort [<BY>]  Order to cycle accounts in (defaults to quota descending) [possible values: quota]
      --asc          Sort ascending
      --desc         Sort descending
  -h, --help         Print help";

const HELP_ADD: &str = "\
Add a Google account

Usage: ag add [OPTIONS]

Options:
  -m, --many  Open the next sign-in automatically after success (Ctrl+C to stop)
  -h, --help  Print help";

const HELP_REMOVE: &str = "\
Remove a saved account

Usage: ag remove [OPTIONS] <ACCOUNT>

Arguments:
  <ACCOUNT>  Account number, email, or unique email prefix

Options:
  -y, --yes   Skip the confirmation prompt
  -h, --help  Print help";

const HELP_UPDATE: &str = "\
Update ag to the latest release

Usage: ag update

Options:
  -h, --help  Print help";

#[derive(Default)]
struct Cli {
    cached: bool,
    json: bool,
    account: Option<String>,
    command: Option<Command>,
    refresh: bool,
    sort: Option<SortBy>,
    asc: bool,
    desc: bool,
}

enum Command {
    Best,
    Repair,
    Next {
        ready: bool,
    },
    Add {
        many: bool,
    },
    Remove {
        account: String,
        yes: bool,
    },
    Export(String),
    Import(String),
    Update,
    #[cfg(any(target_os = "linux", windows))]
    Uninstall {
        purge: bool,
        #[cfg(windows)]
        yes: bool,
    },
}

enum ParseExit {
    Help(&'static str),
    Version,
    Error(String),
}

fn parse_sort_value(val: &str) -> std::result::Result<SortBy, ParseExit> {
    match val {
        "quota" => Ok(SortBy::Quota),
        other => Err(ParseExit::Error(format!(
            "invalid value '{other}' for '--sort [<BY>]' [possible values: quota]"
        ))),
    }
}

/// Whether a token like `-12` should be treated as an account reference
/// (negative numbers are never valid flags).
fn is_negative_ref(token: &str) -> bool {
    token
        .strip_prefix('-')
        .is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
}

/// Expand bundled short flags (`-rm`, `-rsquota`, `-squota`) into separate
/// tokens. Long options and unknown shorts pass through untouched so the
/// parsers below still produce their usual errors.
fn expand_short_flags(args: &[String], bools: &str, sort_flag: bool) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    for arg in args {
        if arg.len() <= 2 || !arg.starts_with('-') || arg.starts_with("--") {
            out.push(arg.clone());
            continue;
        }
        let body = &arg[1..];
        let mut expanded: Vec<String> = Vec::new();
        let mut ok = true;
        for (idx, c) in body.char_indices() {
            if bools.contains(c) {
                expanded.push(format!("-{c}"));
            } else if sort_flag && c == 's' {
                let rest = &body[idx + 1..];
                if rest.is_empty() {
                    expanded.push("-s".into());
                } else {
                    expanded.push(format!("--sort={rest}"));
                }
                break;
            } else {
                ok = false;
                break;
            }
        }
        if ok && !expanded.is_empty() {
            out.extend(expanded);
        } else {
            out.push(arg.clone());
        }
    }
    out
}

impl Cli {
    fn try_parse_from<I, S>(iter: I) -> std::result::Result<Self, ParseExit>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let args: Vec<String> = iter.into_iter().map(Into::into).skip(1).collect();
        if let Some(first) = args.first().map(String::as_str) {
            match first {
                "next" => return Self::parse_listing(&args[1..], true),
                "add" => return parse_add(&args[1..]),
                "remove" | "rm" => return parse_remove(&args[1..]),
                #[cfg(target_os = "linux")]
                "uninstall" => return parse_uninstall(&args[1..]),
                #[cfg(windows)]
                "uninstall" => return uninstall::parse(&args[1..]),
                "export" | "import" => return parse_transfer(first, &args[1..]),
                "update" => return parse_simple(Command::Update, HELP_UPDATE, &args[1..]),
                "repair" => return parse_simple(Command::Repair, HELP_REPAIR, &args[1..]),
                "best" => {
                    if args.len() == 2 && matches!(args[1].as_str(), "-r" | "--refresh") {
                        return Ok(Self {
                            command: Some(Command::Best),
                            refresh: true,
                            ..Self::default()
                        });
                    }
                    return parse_simple(Command::Best, HELP_BEST, &args[1..]);
                }
                "help" => {
                    let text = match args.get(1).map(String::as_str) {
                        Some("best") => HELP_BEST,
                        Some("repair") => HELP_REPAIR,
                        Some("next") => HELP_NEXT,
                        Some("add") => HELP_ADD,
                        Some("remove" | "rm") => HELP_REMOVE,
                        Some("export") => transfer::EXPORT_HELP,
                        Some("import") => transfer::IMPORT_HELP,
                        Some("update") => HELP_UPDATE,
                        #[cfg(any(target_os = "linux", windows))]
                        Some("uninstall") => uninstall::HELP,
                        None => HELP_MAIN,
                        Some(topic) => {
                            return Err(ParseExit::Error(format!(
                                "unrecognized subcommand '{topic}'"
                            )));
                        }
                    };
                    return Err(ParseExit::Help(text));
                }
                _ => {}
            }
        }

        Self::parse_listing(&args, false)
    }

    fn parse_listing(args: &[String], next: bool) -> std::result::Result<Self, ParseExit> {
        let expanded = expand_short_flags(args, if next { "h" } else { "rhV" }, true);
        let args: &[String] = &expanded;
        let mut cli = Self::default();
        let mut ready = false;
        let mut i = 0;
        while i < args.len() {
            let arg = args[i].as_str();
            if let Some(val) = arg.strip_prefix("--sort=") {
                cli.sort = Some(parse_sort_value(val)?);
                i += 1;
                continue;
            }
            match arg {
                "-h" | "--help" => {
                    return Err(ParseExit::Help(if next { HELP_NEXT } else { HELP_MAIN }));
                }
                "-V" | "--version" if !next => return Err(ParseExit::Version),
                "-r" | "--refresh" if !next => cli.refresh = true,
                "--cached" if !next => cli.cached = true,
                "--json" if !next => cli.json = true,
                "--ready" if next => ready = true,
                "--asc" => {
                    if cli.desc {
                        return Err(ParseExit::Error(
                            "the argument '--asc' cannot be used with '--desc'".into(),
                        ));
                    }
                    cli.asc = true;
                }
                "--desc" => {
                    if cli.asc {
                        return Err(ParseExit::Error(
                            "the argument '--desc' cannot be used with '--asc'".into(),
                        ));
                    }
                    cli.desc = true;
                }
                "-s" | "--sort" => {
                    // Only consume the next token when it is the one valid
                    // value; anything else is the account argument, not a
                    // sort value (`ag -s 1` must not eat the account).
                    if args.get(i + 1).is_some_and(|next| next == "quota") {
                        i += 1;
                    }
                    cli.sort = Some(SortBy::Quota);
                }
                "--" if !next => {
                    if let Some(next) = args.get(i + 1) {
                        if cli.account.is_some() {
                            return Err(ParseExit::Error(format!("unexpected argument '{next}'")));
                        }
                        cli.account = Some(next.clone());
                        if args.len() > i + 2 {
                            return Err(ParseExit::Error(format!(
                                "unexpected argument '{}'",
                                args[i + 2]
                            )));
                        }
                    }
                    break;
                }
                other if !next && is_negative_ref(other) => {
                    if cli.account.is_some() {
                        return Err(ParseExit::Error(format!("unexpected argument '{other}'")));
                    }
                    cli.account = Some(other.to_string());
                }
                other if next || other.starts_with('-') => {
                    return Err(ParseExit::Error(format!("unexpected argument '{other}'")));
                }
                other => {
                    if cli.account.is_some() {
                        return Err(ParseExit::Error(format!("unexpected argument '{other}'")));
                    }
                    cli.account = Some(other.to_string());
                }
            }
            i += 1;
        }
        if cli.cached && cli.refresh {
            return Err(ParseExit::Error(
                "--cached cannot be used with --refresh".into(),
            ));
        }
        if cli.account.is_some()
            && !cli.refresh
            && (cli.cached || cli.json || cli.sort.is_some() || cli.asc || cli.desc)
        {
            return Err(ParseExit::Error(
                "listing options cannot be used with an account to switch to \
                 (try `ag` alone, then `ag <account>`)"
                    .into(),
            ));
        }
        if next {
            cli.command = Some(Command::Next { ready });
        }
        Ok(cli)
    }

    fn parse() -> Self {
        // args_os + lossy conversion: std::env::args() panics (abort with
        // panic=abort) on non-UTF-8 argv instead of producing a parse error.
        let argv: Vec<String> = std::env::args_os()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        match Self::try_parse_from(argv) {
            Ok(cli) => cli,
            Err(ParseExit::Help(text)) => {
                let mut stdout = io::stdout().lock();
                let _ = writeln!(stdout, "{text}");
                std::process::exit(0);
            }
            Err(ParseExit::Version) => {
                let mut stdout = io::stdout().lock();
                let _ = writeln!(stdout, "ag {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            Err(ParseExit::Error(msg)) => {
                let mut stderr = io::stderr().lock();
                let _ = writeln!(
                    stderr,
                    "error: {msg}\n\nFor more information, try '--help'."
                );
                std::process::exit(2);
            }
        }
    }
}

fn parse_add(args: &[String]) -> std::result::Result<Cli, ParseExit> {
    let expanded = expand_short_flags(args, "mh", false);
    let mut many = false;
    for arg in &expanded {
        match arg.as_str() {
            "-h" | "--help" => return Err(ParseExit::Help(HELP_ADD)),
            "-m" | "--many" => many = true,
            other => return Err(ParseExit::Error(format!("unexpected argument '{other}'"))),
        }
    }
    Ok(Cli {
        command: Some(Command::Add { many }),
        ..Cli::default()
    })
}

fn parse_remove(args: &[String]) -> std::result::Result<Cli, ParseExit> {
    let expanded = expand_short_flags(args, "yh", false);
    let mut account = None;
    let mut yes = false;
    let mut only_positional = false;
    for arg in &expanded {
        match arg.as_str() {
            "--" if !only_positional => only_positional = true,
            "-h" | "--help" if !only_positional => {
                return Err(ParseExit::Help(HELP_REMOVE));
            }
            "-y" | "--yes" if !only_positional => yes = true,
            other if !only_positional && other.starts_with('-') && !is_negative_ref(other) => {
                return Err(ParseExit::Error(format!("unexpected argument '{other}'")));
            }
            other => {
                if account.is_some() {
                    return Err(ParseExit::Error(format!("unexpected argument '{other}'")));
                }
                account = Some(other.to_string());
            }
        }
    }
    let Some(account) = account else {
        return Err(ParseExit::Error(
            "the following required arguments were not provided: <ACCOUNT>".into(),
        ));
    };
    Ok(Cli {
        command: Some(Command::Remove { account, yes }),
        ..Cli::default()
    })
}

fn parse_transfer(command: &str, args: &[String]) -> std::result::Result<Cli, ParseExit> {
    let export = command == "export";
    let path = match args {
        [] => "ag-accounts.agx".to_owned(),
        [arg] if matches!(arg.as_str(), "-h" | "--help") => {
            return Err(ParseExit::Help(if export {
                transfer::EXPORT_HELP
            } else {
                transfer::IMPORT_HELP
            }));
        }
        [arg] if !arg.starts_with('-') && !arg.is_empty() => arg.clone(),
        _ => return Err(ParseExit::Error(format!("usage: ag {command} [FILE]"))),
    };
    Ok(Cli {
        command: Some(if export {
            Command::Export(path)
        } else {
            Command::Import(path)
        }),
        ..Cli::default()
    })
}

#[cfg(target_os = "linux")]
fn parse_uninstall(args: &[String]) -> std::result::Result<Cli, ParseExit> {
    let mut purge = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return Err(ParseExit::Help(uninstall::HELP)),
            "--purge" if !purge => purge = true,
            other => return Err(ParseExit::Error(format!("unexpected argument '{other}'"))),
        }
    }
    Ok(Cli {
        command: Some(Command::Uninstall { purge }),
        ..Cli::default()
    })
}

fn parse_simple(
    command: Command,
    help: &'static str,
    args: &[String],
) -> std::result::Result<Cli, ParseExit> {
    // Every arm returns, so checking the first argument decides the outcome.
    if let Some(arg) = args.first() {
        match arg.as_str() {
            "-h" | "--help" => return Err(ParseExit::Help(help)),
            other => return Err(ParseExit::Error(format!("unexpected argument '{other}'"))),
        }
    }
    Ok(Cli {
        command: Some(command),
        ..Cli::default()
    })
}

fn color_allowed(stream_tty: bool) -> bool {
    stream_tty
        && std::env::var_os("NO_COLOR").is_none()
        && std::env::var_os("TERM").is_none_or(|v| v != "dumb")
}

fn main() {
    #[cfg(windows)]
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--ide-onboarding-worker"))
    {
        if windows::onboarding_worker().is_err() {
            std::process::exit(1);
        }
        return;
    }
    #[cfg(windows)]
    windows::enable_console();
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    util::install_sigint_handler();
    // Clear the spinner/progress line even when a panic unwinds (or aborts)
    // through interactive code; the wrapped hook preserves default output.
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        ui::restore_cursor();
        ui::clear_progress();
        previous_hook(info);
    }));

    let cli = Cli::parse();
    util::set_color_enabled(color_allowed(io::stdout().is_terminal()));

    if let Err(e) = run(cli) {
        let prefix = if color_allowed(io::stderr().is_terminal()) {
            "\x1b[1m\x1b[31merror:\x1b[0m"
        } else {
            "error:"
        };
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr, "{prefix} {e:#}");
        std::process::exit(1);
    }
}

fn resolve_order(sort: SortBy, asc: bool, desc: bool) -> SortOrder {
    if asc {
        SortOrder::Asc
    } else if desc {
        SortOrder::Desc
    } else {
        sort.default_order()
    }
}

fn run(mut cli: Cli) -> Result<()> {
    if let Some(command) = cli.command.take() {
        return match command {
            Command::Best => cmd_best(cli.refresh),
            Command::Repair => cmd_repair(),
            Command::Next { ready } => {
                let sort = cli.sort.unwrap_or(SortBy::Default);
                cmd_next(sort, resolve_order(sort, cli.asc, cli.desc), ready)
            }
            Command::Add { many } => cmd_add(many),
            Command::Remove { account, yes } => cmd_remove(&account, yes),
            Command::Export(path) => transfer::export(path.as_ref()),
            Command::Import(path) => transfer::import(path.as_ref()),
            Command::Update => cmd_update(),
            #[cfg(target_os = "linux")]
            Command::Uninstall { purge } => uninstall::run(purge),
            #[cfg(windows)]
            Command::Uninstall { purge, yes } => uninstall::run(purge, yes),
        };
    }

    if !cli.refresh
        && let Some(account) = cli.account.as_deref()
    {
        return cmd_switch(SwitchTarget::Query(account));
    }

    cmd_list(&cli)
}

fn cmd_list(cli: &Cli) -> Result<()> {
    let sort = cli.sort.unwrap_or(SortBy::Default);
    let options = render::ViewOptions {
        sort,
        order: resolve_order(sort, cli.asc, cli.desc),
        spinner_frame: 0,
    };
    let output = |views: &[model::AccountView]| -> Result<()> {
        if cli.json {
            let mut ordered: Vec<_> = views.iter().collect();
            render::sort_view_refs(&mut ordered, sort, options.order);
            let mut stdout = io::stdout().lock();
            serde_json::to_writer(&mut stdout, &ordered)?;
            writeln!(stdout)?;
        } else {
            render::print_dashboard(views, options);
        }
        Ok(())
    };
    if cli.cached {
        return output(&accounts::offline_views()?);
    }
    let interactive = !cli.json && io::stdout().is_terminal();
    // Keep the cursor hidden across frames, including the initial cache lookup.
    // Ctrl+C follows the same return path as other refresh errors.
    let _cursor = interactive.then(ui::hide_cursor);
    let mut rendered_lines: usize = 0;
    let mut spinner_frame: usize = 0;

    let mut render_frame = |views: &[model::AccountView], pending: usize| {
        if !interactive {
            return;
        }
        let frame_opts = render::ViewOptions {
            spinner_frame,
            ..options
        };
        spinner_frame = spinner_frame.wrapping_add(1);
        let mut lines = render::dashboard_lines(views, frame_opts);
        if pending > 0
            && let Some(rows) = render::terminal_height()
        {
            lines = render::fit_live_frame(lines, rows.saturating_sub(1));
        }
        if let Err(e) = redraw_in_place(&lines, &mut rendered_lines) {
            static WARNED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                eprintln!("warning: terminal redraw failed: {e}");
            }
        }
    };

    // Only the interactive dashboard can replace this provisional frame.
    // Normal initialization below still reports any index or cache errors.
    if interactive
        && cli.account.is_none()
        && let Ok(views) = accounts::offline_views()
        && views.iter().any(|view| view.quota.is_some())
    {
        render_frame(&views, views.len());
    }
    let (ctx, selection) = if let Some(list) = cli.account.as_deref() {
        let (ctx, selected) = accounts::selected_context(list)?;
        (ctx, Some(selected))
    } else {
        (accounts::load_context()?, None)
    };
    let out = accounts::refresh_views_streaming(
        &ctx,
        cli.refresh,
        selection.as_deref(),
        &mut render_frame,
    )?;

    if !interactive {
        output(&out.views)?;
    }

    Ok(())
}

/// Redraws a block of lines in place without clearing terminal scrollback.
/// Write failures are reported to the caller instead of being swallowed.
fn redraw_in_place(lines: &[String], prev_count: &mut usize) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    if *prev_count > 0 {
        write!(stdout, "\x1b[{}A\r", *prev_count)?;
    }
    let mut printed = 0usize;
    let mut result = Ok(());
    for line in lines {
        for sub in line.split('\n') {
            if let Err(e) = writeln!(stdout, "{}\x1b[K", sub.trim_end_matches('\r')) {
                result = Err(e);
            }
            printed += 1;
        }
    }
    if printed < *prev_count {
        let _ = write!(stdout, "\x1b[J");
    }
    let _ = stdout.flush();
    *prev_count = printed;
    result
}

fn cmd_switch(account: SwitchTarget<'_>) -> Result<()> {
    let _guard = ui::ProgressGuard;
    let config = store::load_config()?;
    let progress = progress_fn();
    let outcome = accounts::switch_to(account, &config, &progress)?;
    ui::clear_progress();
    render::print_switch(&outcome);
    Ok(())
}

fn cmd_best(force: bool) -> Result<()> {
    let _guard = ui::ProgressGuard;
    ui::progress_line("Checking available quota...");
    let ctx = accounts::load_context()?;
    let now = util::now_ts();
    let since = if force {
        now
    } else {
        now.saturating_sub(ctx.config.cache_ttl().as_secs() as i64 - 1)
    };
    let out = accounts::refresh_views_streaming(&ctx, force, None, &mut |_, _| {})?;
    let best = accounts::best_account(&out.views, since)?;
    ui::clear_progress();
    if util::interrupted() {
        bail!("interrupted by user");
    }
    if best.active
        && store::read_active_credential()?
            .and_then(|c| c.email())
            .is_some_and(|e| e.eq_ignore_ascii_case(&best.email))
    {
        ui::status(
            ui::Level::Ok,
            format!(
                "#{} {} already has the most usable quota",
                best.number, best.email
            ),
        );
        return Ok(());
    }
    cmd_switch(SwitchTarget::SelectedEmail(&best.email))
}

fn cmd_repair() -> Result<()> {
    let _guard = ui::ProgressGuard;
    ui::progress_line("Checking saved sign-ins...");
    let ctx = accounts::load_context()?;
    let out = accounts::refresh_views_streaming(&ctx, true, None, &mut |_, _| {})?;
    ui::clear_progress();
    let mut repaired = 0;
    let mut unchecked = 0;
    for view in &out.views {
        if util::interrupted() {
            bail!("repair interrupted");
        }
        let email = &view.email;
        let expected = ctx
            .vault
            .find_email(email)
            .context("account changed during repair; run ag repair again")?;
        if !accounts::needs_repair(view, expected) {
            if view.error.is_some() {
                unchecked += 1;
                ui::status(
                    ui::Level::Warn,
                    format!("#{} could not be checked. Skipping.", view.number),
                );
            }
            continue;
        }
        accounts::prepare_repair(expected)?;
        ui::hint(format!(
            "Sign in as #{} {email} (Ctrl+C to stop)",
            view.number
        ));
        let replacement = auth::add_account(&ctx.config, Some(email), true)
            .with_context(|| format!("sign-in failed for {email}"))?;
        accounts::repair_account(expected, replacement, &ctx.config, &progress_fn())
            .with_context(|| format!("could not repair {email}"))?;
        ui::clear_progress();
        ui::status(ui::Level::Ok, format!("Repaired #{} {email}", view.number));
        repaired += 1;
    }
    if unchecked > 0 {
        bail!("repaired {repaired}. Could not check {unchecked} account(s). Run ag -r for details");
    }
    if repaired == 0 {
        ui::hint("No saved accounts need sign-in.");
    }
    Ok(())
}

fn cmd_next(sort: SortBy, order: SortOrder, ready: bool) -> Result<()> {
    let views = accounts::next_views(ready)?;
    let target_email = accounts::next_account_email(&views, sort, order, ready)?;
    cmd_switch(SwitchTarget::SelectedEmail(&target_email))
}

fn cmd_add(many: bool) -> Result<()> {
    // The guard clears the spinner on every exit path, including the `?`
    // propagation from a failed sign-in.
    let _guard = ui::ProgressGuard;
    let config = accounts::config_only()?;
    if many {
        ui::hint("Next sign-in opens automatically. Press Ctrl+C to stop.");
    }
    run_add_loop(many, || {
        let account =
            auth::add_account(&config, None, true).context("adding the Google account failed")?;
        let account_email = account.email.clone();
        let ((was_new, saved, number), _) = store::update_vault(|vault| {
            let existing = vault.find_email(&account_email).cloned();
            let was_new = existing.is_none();
            let mut next = account.clone();
            if let Some(previous) = &existing
                && next.name.is_none()
            {
                next.name = previous.name.clone();
            }
            vault.upsert(next);
            let saved = vault
                .find_email(&account_email)
                .cloned()
                .context("the added account disappeared from the vault")?;
            let number = vault
                .accounts
                .iter()
                .position(|account| account.email.eq_ignore_ascii_case(&account_email))
                .map_or(0, |index| index + 1);
            Ok((was_new, saved, number))
        })?;

        ui::clear_progress();

        if was_new {
            ui::status(
                ui::Level::Ok,
                format!(
                    "Added {} {}",
                    format!("#{number}").dimmed(),
                    saved.email.bold()
                ),
            );
            ui::hint(format!("ag {number} to switch"));
        } else {
            ui::status(
                ui::Level::Warn,
                format!(
                    "Already saved as {} {} — credentials refreshed",
                    format!("#{number}").dimmed(),
                    saved.email.bold()
                ),
            );
            ui::hint("wanted a new account? pick a different one in the browser");
        }

        if many && util::interrupted() {
            return Ok(());
        }

        // One-go completion: accounts Google flags for verification need the
        // in-app sign-in plus the browser validation step before the quota
        // API accepts them. Healthy accounts return immediately.
        match accounts::complete_account_verification(&saved.email, &config, &progress_fn()) {
            Ok(accounts::VerificationOutcome::Completed) => {
                ui::status(
                    ui::Level::Ok,
                    format!("{} verified and signed in", saved.email.bold()),
                );
            }
            Ok(accounts::VerificationOutcome::AlreadyHealthy) => {}
            Err(e) if many => {
                return Err(e)
                    .with_context(|| format!("{} was saved but verification failed", saved.email));
            }
            Err(e) => {
                ui::status(
                    ui::Level::Warn,
                    format!("{} still needs attention: {e:#}", saved.email.bold()),
                );
                ui::hint("finish sign-in/verification, then run `ag add` again");
            }
        }

        Ok(())
    })
}

fn run_add_loop(many: bool, mut add_one: impl FnMut() -> Result<()>) -> Result<()> {
    if !many {
        return add_one();
    }
    while !util::interrupted() {
        let result = add_one();
        if util::interrupted() {
            break;
        }
        result?;
    }
    Ok(())
}

fn cmd_remove(account: &str, yes: bool) -> Result<()> {
    let target = accounts::find_account(account)?;
    if !yes {
        if !io::stdin().is_terminal() {
            bail!("pass --yes (-y) to remove an account in a non-interactive shell");
        }
        let answer = util::select_with_prompt(&format!("Remove {}? [y/N]: ", target.email.bold()))?;
        if !matches!(answer.as_str(), "y" | "Y" | "yes" | "YES") {
            // Non-zero exit so chained commands (`ag remove 2 && ag next`)
            // do not proceed as if the removal happened.
            let mut stdout = io::stdout().lock();
            let _ = writeln!(stdout, "Cancelled.");
            bail!("cancelled");
        }
    }
    let removed = accounts::remove_account(&target.email)?;
    ui::status(ui::Level::Ok, format!("Removed {}", removed.email.bold()));
    Ok(())
}

fn cmd_update() -> Result<()> {
    // The checksum and startup checks continue after the bar reaches 100%.
    let _cursor = ui::interactive_download().then(ui::hide_cursor);
    let outcome = update::run()?;
    if outcome.updated {
        ui::status(
            ui::Level::Ok,
            format!(
                "Updated ag {} -> {}",
                outcome.current.dimmed(),
                outcome.latest.bold()
            ),
        );
    } else {
        let mut stdout = io::stdout().lock();
        let _ = writeln!(stdout, "ag {} is up to date.", outcome.current.bold());
    }
    Ok(())
}

fn progress_fn() -> impl Fn(&str) {
    move |msg: &str| {
        ui::progress_line(msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_repeats_without_input_until_first_failure() {
        let mut attempts = 0;
        let result = run_add_loop(true, || {
            attempts += 1;
            match attempts {
                1 | 2 => Ok(()),
                3 => bail!("verification failed"),
                _ => panic!("opened another tab after failure"),
            }
        });
        assert_eq!(attempts, 3);
        assert_eq!(result.unwrap_err().to_string(), "verification failed");
    }

    #[test]
    fn single_add_stops_after_one_success() {
        let mut attempts = 0;
        run_add_loop(false, || {
            attempts += 1;
            assert_eq!(attempts, 1);
            Ok(())
        })
        .unwrap();
        assert_eq!(attempts, 1);
    }

    #[test]
    fn cli_parses_standard_flags_and_commands() {
        let cli = Cli::try_parse_from(["ag", "-s", "quota", "--asc"])
            .ok()
            .unwrap();
        assert_eq!(cli.sort, Some(SortBy::Quota));
        assert_eq!(
            resolve_order(cli.sort.unwrap(), cli.asc, cli.desc),
            SortOrder::Asc
        );

        let cli = Cli::try_parse_from(["ag", "-s"]).ok().unwrap();
        assert_eq!(cli.sort, Some(SortBy::Quota));
        assert_eq!(
            resolve_order(cli.sort.unwrap(), cli.asc, cli.desc),
            SortOrder::Desc
        );

        let cli = Cli::try_parse_from(["ag", "-s", "--asc"]).ok().unwrap();
        assert_eq!(cli.sort, Some(SortBy::Quota));
        assert_eq!(
            resolve_order(cli.sort.unwrap(), cli.asc, cli.desc),
            SortOrder::Asc
        );

        let cli = Cli::try_parse_from(["ag", "-s", "-r"]).ok().unwrap();
        assert_eq!(cli.sort, Some(SortBy::Quota));
        assert!(cli.refresh);

        let cli = Cli::try_parse_from(["ag", "--sort", "quota"]).ok().unwrap();
        assert_eq!(cli.sort, Some(SortBy::Quota));
        assert_eq!(
            resolve_order(cli.sort.unwrap(), cli.asc, cli.desc),
            SortOrder::Desc
        );

        let cli = Cli::try_parse_from(["ag", "next", "-s"]).ok().unwrap();
        assert_eq!(cli.sort, Some(SortBy::Quota));
        assert!(matches!(cli.command, Some(Command::Next { ready: false })));

        let cli = Cli::try_parse_from(["ag", "rohit"]).ok().unwrap();
        assert_eq!(cli.account.as_deref(), Some("rohit"));
        assert!(cli.command.is_none());

        let cli = Cli::try_parse_from(["ag", "next", "-s", "quota"])
            .ok()
            .unwrap();
        assert_eq!(cli.sort, Some(SortBy::Quota));
        assert!(matches!(cli.command, Some(Command::Next { ready: false })));

        let cli = Cli::try_parse_from(["ag", "add", "-m"]).ok().unwrap();
        assert!(matches!(cli.command, Some(Command::Add { many: true })));

        let cli = Cli::try_parse_from(["ag", "rm", "2", "-y"]).ok().unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Remove { yes: true, .. })
        ));

        let cli = Cli::try_parse_from(["ag", "update"]).ok().unwrap();
        assert!(matches!(cli.command, Some(Command::Update)));

        let cli = Cli::try_parse_from(["ag", "--json", "--cached", "-s"])
            .ok()
            .unwrap();
        assert!(cli.cached && cli.json);
        let cli = Cli::try_parse_from(["ag", "next", "--ready", "--sort=quota", "--asc"])
            .ok()
            .unwrap();
        assert!(matches!(cli.command, Some(Command::Next { ready: true })) && cli.asc);
        for args in [
            ["--cached", "-r"],
            ["--json", "1"],
            ["--cached", "1"],
            ["next", "--json"],
            ["--asc", "--desc"],
        ] {
            assert!(Cli::try_parse_from(["ag", args[0], args[1]]).is_err());
        }
        assert!(Cli::try_parse_from(["ag", "next", "--asc", "--desc"]).is_err());
        assert!(Cli::try_parse_from(["ag", "--no-color"]).is_err());
        assert!(Cli::try_parse_from(["ag", "-s", "gemini"]).is_err());
        assert!(Cli::try_parse_from(["ag", "add", "--via-cli"]).is_err());
        assert!(Cli::try_parse_from(["ag", "update", "-c"]).is_err());
        assert!(Cli::try_parse_from(["ag", "update", "-f"]).is_err());
    }

    #[test]
    fn cli_best_repair_and_selective_refresh() {
        for flag in ["-r", "--refresh"] {
            let cli = Cli::try_parse_from(["ag", "best", flag]).ok().unwrap();
            assert!(matches!(cli.command, Some(Command::Best)) && cli.refresh);
            let cli = Cli::try_parse_from(["ag", flag, "2,5", "--json", "-s"])
                .ok()
                .unwrap();
            assert!(cli.refresh && cli.json && cli.account.as_deref() == Some("2,5"));
        }
        assert!(matches!(
            Cli::try_parse_from(["ag", "repair"]).ok().unwrap().command,
            Some(Command::Repair)
        ));
        for command in ["best", "repair"] {
            assert!(matches!(
                Cli::try_parse_from(["ag", command, "--help"]),
                Err(ParseExit::Help(_))
            ));
            assert!(Cli::try_parse_from(["ag", command, "unexpected"]).is_err());
        }
        assert!(Cli::try_parse_from(["ag", "-r", "1", "--cached"]).is_err());
    }

    #[test]
    fn cli_rejects_listing_flags_with_an_account() {
        for args in [
            ["ag", "-s", "1"],
            ["ag", "--cached", "1"],
            ["ag", "--asc", "1"],
            ["ag", "1", "-s"],
            ["ag", "-s", "rohit@gmail.com"],
        ] {
            assert!(
                Cli::try_parse_from(args).is_err(),
                "expected error for {args:?}"
            );
        }
        // `-s` must not eat the account token as a sort value; with the
        // account conflict above, the error proves it was treated as one.
        let cli = Cli::try_parse_from(["ag", "-s"]).ok().unwrap();
        assert_eq!(cli.sort, Some(SortBy::Quota));
        assert!(cli.account.is_none());
    }

    #[test]
    fn cli_supports_bundled_short_flags_and_negative_refs() {
        let cli = Cli::try_parse_from(["ag", "-rs"]).ok().unwrap();
        assert!(cli.refresh);
        assert_eq!(cli.sort, Some(SortBy::Quota));

        let cli = Cli::try_parse_from(["ag", "-squota"]).ok().unwrap();
        assert_eq!(cli.sort, Some(SortBy::Quota));

        // -h inside a bundle expands and shows help (a ParseExit, not a Cli).
        assert!(Cli::try_parse_from(["ag", "add", "-mh"]).is_err());

        let cli = Cli::try_parse_from(["ag", "rm", "-y", "--", "-1"])
            .ok()
            .unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Remove { account: ref a, yes: true }) if a == "-1"
        ));

        let cli = Cli::try_parse_from(["ag", "-1"]).ok().unwrap();
        assert_eq!(cli.account.as_deref(), Some("-1"));
    }
}
