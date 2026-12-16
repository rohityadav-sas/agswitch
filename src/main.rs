mod accounts;
mod auth;
mod cdp;
mod history;
mod model;
mod onboarding;
mod quota;
mod render;
mod store;
mod ui;
mod uninstall;
mod update;
mod util;

use anyhow::{Context, Result, bail};
use chrono::TimeZone;
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};
use std::io::{self, IsTerminal, Write};
use std::time::{Duration, Instant};

use accounts::DoctorLevel;
use model::AccountView;
use util::Styled;

#[derive(Parser)]
#[command(
    name = "ag",
    bin_name = "ag",
    version,
    about = "Account switcher and usage dashboard for Antigravity",
    long_about = None,
    subcommand_precedence_over_arg = true,
    override_usage = "ag [OPTIONS] [ACCOUNT]\n       ag <COMMAND>",
    after_help = "Examples:\n  ag              usage table\n  ag 1            switch to account 1\n  ag alice        switch by email prefix\n  ag --filter work  narrow the table\n  ag --sort ready  put usable accounts first\n  ag add          add a Google account\n  ag add --many   add several accounts, q to finish\n  ag login 4      refresh an expired session\n  ag rm 2         remove a saved account\n  ag onboarding off  stop marking the terms modal\n  ag -w           live table, refresh every 60s\n  ag update       update ag in place\n  ag uninstall    remove ag and its saved data"
)]
struct Cli {
    /// Account to switch to: number, saved name, email, or unique prefix
    #[arg(value_name = "ACCOUNT")]
    account: Option<String>,

    #[command(subcommand)]
    command: Option<Command>,

    /// Watch quotas and redraw the table every minute
    #[arg(short = 'w', long = "watch", global = true)]
    watch: bool,

    /// Show detailed cards instead of the table
    #[arg(long = "cards", global = true)]
    cards: bool,

    /// Use compact rows
    #[arg(long, global = true)]
    compact: bool,

    /// Show only accounts matching this text (email, name, or label)
    #[arg(short = 'f', long, global = true, value_name = "QUERY")]
    filter: Option<String>,

    /// Row order: `default` keeps saved order, `ready` puts usable accounts first
    #[arg(
        long,
        global = true,
        value_enum,
        default_value = "default",
        value_name = "ORDER"
    )]
    sort: SortMode,

    /// JSON output
    #[arg(long, global = true)]
    json: bool,

    /// Disable colors
    #[arg(long = "no-color", global = true)]
    no_color: bool,

    /// Switch even if already active
    #[arg(long, global = true)]
    force: bool,

    /// Restart the language server instead of hot-swapping
    #[arg(long, global = true)]
    restart: bool,

    /// Do not reload Antigravity's window
    #[arg(long = "no-ui-reload", global = true)]
    no_ui_reload: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum OnboardingAction {
    On,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum SortMode {
    /// Keep the saved-account order
    Default,
    /// Put usable accounts first and exhausted accounts last
    Ready,
}

#[derive(Subcommand)]
enum Command {
    /// Show the usage table
    #[command(alias = "ls")]
    List {
        /// Ignore the cache and refresh every account
        #[arg(long)]
        refresh: bool,
        /// Fetch per-model quota as well
        #[arg(long)]
        models: bool,
    },
    /// Show the usage table from the cache
    Table,
    /// Show detailed account card(s)
    Card {
        /// Account number, name, email, or prefix
        #[arg(value_name = "ACCOUNT")]
        account: Option<String>,
    },
    /// Active account and app
    Status,
    /// Refresh Antigravity's window
    Reload,
    /// Quota only (one or all accounts)
    Usage {
        #[arg(value_name = "ACCOUNT")]
        account: Option<String>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        models: bool,
        #[arg(long)]
        refresh: bool,
    },
    /// Add a Google account
    Add {
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        email: Option<String>,
        /// Use the official agy CLI instead of native OAuth
        #[arg(long = "via-cli")]
        via_cli: bool,
        /// Switch to the account after adding it
        #[arg(long = "use")]
        use_account: bool,
        /// Add several accounts in a row (press q to finish)
        #[arg(long, conflicts_with_all = ["label", "email", "use_account"])]
        many: bool,
    },
    /// Sign in again to refresh a saved account
    Login {
        #[arg(value_name = "ACCOUNT")]
        account: String,
        /// Use the official agy CLI instead of native OAuth
        #[arg(long = "via-cli")]
        via_cli: bool,
    },
    /// Save the current account
    Adopt {
        #[arg(long)]
        label: Option<String>,
    },
    /// Remove a saved account
    #[command(name = "rm", alias = "remove")]
    Remove {
        account: String,
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Rename a saved account
    Rename { account: String, label: String },
    #[command(hide = true)]
    Switch { account: String },
    /// Poll quotas, record history, and notify
    #[command(name = "monitor", alias = "watch")]
    Watch {
        /// Poll interval (for example 30s or 5m); defaults to the config value
        #[arg(long)]
        interval: Option<String>,
        #[arg(long)]
        once: bool,
    },
    /// Quota history
    Log {
        #[arg(long)]
        account: Option<String>,
        #[arg(long, default_value = "7d")]
        since: String,
        #[arg(long, default_value_t = 40)]
        limit: usize,
    },
    /// Diagnose setup
    Doctor,
    /// Control automatic acceptance of Antigravity's terms modal
    Onboarding {
        /// Turn automatic acceptance on or off; omit to show the current setting
        #[arg(value_enum)]
        action: Option<OnboardingAction>,
    },
    /// Update ag to the latest release
    #[command(alias = "upgrade")]
    Update {
        /// Only check for a newer release
        #[arg(long)]
        check: bool,
        /// Reinstall even if the current version is latest
        #[arg(long)]
        force: bool,
    },
    /// Sign out active slot
    Logout {
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Remove ag and its saved data
    Uninstall {
        /// Skip the confirmation prompt
        #[arg(long, short = 'y')]
        yes: bool,
        /// Keep saved accounts, config, and history
        #[arg(long = "keep-data")]
        keep_data: bool,
    },
}

fn main() {
    // Behave like a normal Unix filter when a pager or `head` closes the pipe
    // instead of panicking from a failed println!.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    // `reqwest` is built with `rustls-no-provider`; install the smaller ring
    // backend before any HTTP client is created.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cli = Cli::parse();
    let color =
        !cli.no_color && io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    util::set_color_enabled(color);
    let json = cli.json;
    if let Err(e) = run(cli) {
        if json {
            println!("{}", json!({"error": format!("{e:#}")}));
        } else {
            eprintln!("{} {e:#}", "error:".red().bold());
        }
        std::process::exit(1);
    }
}

fn run(mut cli: Cli) -> Result<()> {
    if let Some(command) = cli.command.take() {
        return run_command(command, &cli);
    }
    if cli.watch {
        if cli.account.is_some() {
            bail!("`-w` watches quotas; it cannot be combined with a switch");
        }
        if cli.json {
            bail!("`-w` needs a terminal; omit --json");
        }
        return cmd_watch_dashboard(Duration::from_secs(60), &cli);
    }
    if let Some(account) = cli.account.clone() {
        return cmd_switch(&account, &cli);
    }
    if cli.json {
        return cmd_json_overview(&cli);
    }
    if cli.cards {
        return cmd_cards(None, cli.compact, &cli);
    }
    if cli.restart || cli.no_ui_reload {
        bail!(
            "`--restart` and `--no-ui-reload` modify a switch; \
             run `ag <account>`, or use `ag reload` to refresh the current window"
        );
    }
    cmd_overview(cli.compact, &cli)
}

fn filter_query(cli: &Cli) -> Option<&str> {
    cli.filter
        .as_deref()
        .map(str::trim)
        .filter(|query| !query.is_empty())
}

fn ready_first(cli: &Cli) -> bool {
    cli.sort == SortMode::Ready
}

fn apply_filter(mut views: Vec<AccountView>, query: Option<&str>) -> Vec<AccountView> {
    if let Some(query) = query {
        views.retain(|view| view.matches_filter(query));
    }
    views
}

fn cmd_overview(compact: bool, cli: &Cli) -> Result<()> {
    let ctx = accounts::load_context()?;
    let query = filter_query(cli);
    let views = accounts::cached_views(&ctx);
    let daemon = util::current_daemon();
    render::print_dashboard(
        &views,
        util::find_app_pid().is_some(),
        daemon.as_ref().map(|d| d.ls_version.as_str()),
        daemon.as_ref().map(|d| d.http_port),
        None,
        render::ViewOptions {
            filter: query,
            force_compact: compact,
            ready_first: ready_first(cli),
        },
    );
    Ok(())
}

fn cmd_json_overview(cli: &Cli) -> Result<()> {
    let ctx = accounts::load_context()?;
    let mut views = apply_filter(accounts::cached_views(&ctx), filter_query(cli));
    if ready_first(cli) {
        render::sort_ready(&mut views);
    }
    print_json(&accounts_json(
        &views,
        util::find_app_pid().is_some(),
        util::app_version(),
    ))?;
    Ok(())
}

fn cmd_cards(account: Option<&str>, compact: bool, cli: &Cli) -> Result<()> {
    let ctx = accounts::load_context()?;
    let views = accounts::cached_views(&ctx);
    if let Some(query) = account {
        let index = model::resolve_index(&ctx.vault.accounts, query)?;
        let view = views
            .get(index)
            .context("account disappeared from the list")?;
        render::print_card(view);
    } else {
        render::print_cards(
            &views,
            render::ViewOptions {
                filter: filter_query(cli),
                force_compact: compact,
                ready_first: ready_first(cli),
            },
        );
    }
    Ok(())
}

fn run_command(command: Command, cli: &Cli) -> Result<()> {
    match command {
        Command::List { refresh, models } => cmd_list(refresh, models, cli),
        Command::Table => {
            if cli.json {
                cmd_json_overview(cli)
            } else if cli.cards {
                cmd_cards(None, cli.compact, cli)
            } else {
                cmd_overview(cli.compact, cli)
            }
        }
        Command::Card { account } => cmd_cards(account.as_deref(), cli.compact, cli),
        Command::Status => cmd_status(cli),
        Command::Reload => cmd_reload(cli),
        Command::Usage {
            account,
            all,
            models,
            refresh,
        } => cmd_usage(account.as_deref(), all, models, refresh, cli),
        Command::Add {
            label,
            email,
            via_cli,
            use_account,
            many,
        } => cmd_add(
            label.as_deref(),
            email.as_deref(),
            via_cli,
            use_account,
            many,
            cli,
        ),
        Command::Login { account, via_cli } => cmd_login(&account, via_cli, cli),
        Command::Adopt { label } => cmd_adopt(label.as_deref(), cli),
        Command::Remove { account, yes } => cmd_remove(&account, yes, cli),
        Command::Rename { account, label } => cmd_rename(&account, &label, cli),
        Command::Switch { account } => cmd_switch(&account, cli),
        Command::Watch { interval, once } => cmd_watch(interval.as_deref(), once, cli),
        Command::Log {
            account,
            since,
            limit,
        } => cmd_log(account.as_deref(), &since, limit, cli),
        Command::Doctor => cmd_doctor(cli),
        Command::Onboarding { action } => cmd_onboarding(action, cli),
        Command::Update { check, force } => cmd_update(check, force, cli),
        Command::Logout { yes } => cmd_logout(yes, cli),
        Command::Uninstall { yes, keep_data } => cmd_uninstall(yes, keep_data, cli),
    }
}

fn cmd_list(refresh: bool, include_models: bool, cli: &Cli) -> Result<()> {
    ui::progress_line("Refreshing quotas...", cli.json);
    let out = accounts::list_views(refresh, include_models)?;
    ui::clear_progress(cli.json);
    let query = filter_query(cli);
    if cli.json {
        let mut views = apply_filter(out.views, query);
        if ready_first(cli) {
            render::sort_ready(&mut views);
        }
        print_json(&accounts_json(
            &views,
            util::find_app_pid().is_some(),
            util::app_version(),
        ))?;
    } else if cli.cards {
        render::print_cards(
            &out.views,
            render::ViewOptions {
                filter: query,
                force_compact: cli.compact,
                ready_first: ready_first(cli),
            },
        );
    } else {
        let daemon = util::current_daemon();
        render::print_dashboard(
            &out.views,
            util::find_app_pid().is_some(),
            daemon.as_ref().map(|d| d.ls_version.as_str()),
            daemon.as_ref().map(|d| d.http_port),
            None,
            render::ViewOptions {
                filter: query,
                force_compact: cli.compact,
                ready_first: ready_first(cli),
            },
        );
    }
    Ok(())
}

fn cmd_status(cli: &Cli) -> Result<()> {
    let ctx = accounts::load_context()?;
    let out = accounts::refresh_views(&ctx, false, false)?;
    let active = out.views.iter().find(|v| v.active);
    if cli.json {
        let value = json!({
            "active": active.map(view_json),
            "accounts": out.views.iter().map(view_json).collect::<Vec<_>>(),
            "app_running": util::find_app_pid().is_some(),
            "language_server": util::current_daemon().map(|d| json!({
                "pid": d.pid,
                "http_port": d.http_port,
                "version": d.ls_version,
            })),
        });
        print_json(&value)?;
    } else {
        let daemon = util::current_daemon();
        render::print_status(
            active,
            util::find_app_pid().is_some(),
            daemon.as_ref().map(|d| d.ls_version.as_str()),
            daemon.as_ref().map(|d| d.http_port),
            ctx.active_email.as_deref(),
        );
    }
    Ok(())
}

fn cmd_usage(
    account: Option<&str>,
    all: bool,
    include_models: bool,
    _refresh: bool,
    cli: &Cli,
) -> Result<()> {
    ui::progress_line("Refreshing quotas...", cli.json);
    let out = accounts::list_views(true, include_models)?;
    ui::clear_progress(cli.json);
    let mut views: Vec<&AccountView> = if all {
        out.views.iter().collect()
    } else if let Some(query) = account {
        let idx = model::resolve_index(&out.vault.accounts, query)?;
        let email = &out.vault.accounts[idx].email;
        vec![
            out.views
                .iter()
                .find(|v| v.email.eq_ignore_ascii_case(email))
                .context("account disappeared from the list")?,
        ]
    } else {
        out.views.iter().filter(|v| v.active).collect()
    };
    let query = filter_query(cli);
    if let Some(query) = query {
        views.retain(|view| view.matches_filter(query));
    }
    if views.is_empty() {
        if let Some(query) = query {
            bail!("no accounts match \"{query}\"");
        }
        bail!("no active account; pass an account name or use --all");
    }
    views.sort_by_key(|a| std::cmp::Reverse(a.active));
    if cli.json {
        print_json(&json!({
            "accounts": views.iter().map(|v| view_json(v)).collect::<Vec<_>>(),
            "app_running": util::find_app_pid().is_some(),
        }))?;
        return Ok(());
    }
    render::print_usage(&views, include_models);
    Ok(())
}

fn cmd_add(
    label: Option<&str>,
    email: Option<&str>,
    via_cli: bool,
    use_account: bool,
    many: bool,
    cli: &Cli,
) -> Result<()> {
    let ctx = accounts::load_context()?;
    let mut config = ctx.config.clone();
    if cli.no_ui_reload {
        config.ui_reload = false;
    }
    let show_ui = !cli.json;
    loop {
        let account = if via_cli {
            auth::add_via_cli(&ctx.config, label, email, show_ui)
                .context("adding the account with the official CLI failed")?
        } else {
            auth::add_account(&ctx.config, label, email, show_ui).with_context(
                || "native OAuth add failed; retry with `ag add --via-cli` if needed",
            )?
        };
        let account_email = account.email.clone();
        let ((was_new, saved, number), _) = store::update_vault(|vault| {
            let existing = vault.find_email(&account_email).cloned();
            let was_new = existing.is_none();
            let mut next = account.clone();
            if let Some(previous) = &existing {
                // Keep the saved name when re-adding without --label; an
                // explicit --label still updates it.
                if label.is_none() && next.label == model::suggest_label(&account_email) {
                    next.label = previous.label.clone();
                }
                if next.name.is_none() {
                    next.name = previous.name.clone();
                }
            }
            if let Some(label) = label.map(str::trim).filter(|label| !label.is_empty())
                && vault.accounts.iter().any(|saved| {
                    !saved.email.eq_ignore_ascii_case(&account_email)
                        && saved.display_label().eq_ignore_ascii_case(label)
                })
            {
                bail!("another account already uses the name '{label}'");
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

        let switched = if use_account {
            Some(accounts::switch_to(
                &saved.email,
                &config,
                false,
                false,
                &progress_fn(cli.json),
            )?)
        } else {
            None
        };
        ui::clear_progress(cli.json);

        if cli.json {
            let mut value = json!({
                "added": was_new,
                "email": saved.email,
                "label": saved.display_label(),
                "name": saved.name,
            });
            if let Some(outcome) = &switched {
                value["switch"] = serde_json::to_value(outcome)?;
            }
            print_json(&value)?;
        } else {
            if was_new {
                ui::status(
                    ui::Level::Ok,
                    format!(
                        "Added {} {}  {}",
                        format!("#{number}").dimmed(),
                        saved.display_label().bold(),
                        saved.email.dimmed()
                    ),
                );
                ui::hint(format!("ag {number} to switch · ag rename {number} <name>"));
            } else {
                ui::status(
                    ui::Level::Warn,
                    format!(
                        "Already saved as {} {} — credentials refreshed",
                        format!("#{number}").dimmed(),
                        saved.display_label().bold()
                    ),
                );
                ui::hint("wanted a new account? pick a different one in the browser");
            }
            if let Some(outcome) = &switched {
                render::print_switch(outcome);
            }
        }

        if !many || cli.json || !io::stdin().is_terminal() {
            break;
        }
        let prompt = format!(
            "{} {}",
            "↵".blue().bold(),
            "add another · q to finish ".dimmed()
        );
        let answer = util::prompt_line(&prompt)?;
        if answer.is_none() {
            println!();
        }
        if !many_continue(answer.as_deref()) {
            break;
        }
    }
    Ok(())
}

/// Whether `ag add --many` should add another account. EOF and `q` stop.
fn many_continue(answer: Option<&str>) -> bool {
    answer.is_some_and(|answer| !answer.eq_ignore_ascii_case("q"))
}

fn cmd_login(account: &str, via_cli: bool, cli: &Cli) -> Result<()> {
    let ctx = accounts::load_context()?;
    let index = model::resolve_index(&ctx.vault.accounts, account)?;
    let target = ctx.vault.accounts[index].clone();
    let label = target.display_label();
    let mut config = ctx.config.clone();
    if cli.no_ui_reload {
        config.ui_reload = false;
    }
    let interactive = !cli.json;

    let fresh = if via_cli {
        auth::add_via_cli(&ctx.config, Some(&label), Some(&target.email), interactive)
            .context("refreshing the account with the official CLI failed")?
    } else {
        auth::add_account(&ctx.config, Some(&label), Some(&target.email), interactive)
            .context("refreshing the account with native OAuth failed")?
    };
    if !fresh.email.eq_ignore_ascii_case(&target.email) {
        bail!(
            "signed in as {} instead of {}; the saved account was not changed",
            fresh.email,
            target.email
        );
    }

    let target_email = target.email.clone();
    let (saved, _) = store::update_vault(|vault| {
        let saved = vault
            .find_email_mut(&target_email)
            .context("the account was removed while signing in")?;
        saved.credential = fresh.credential.clone();
        if fresh.name.is_some() {
            saved.name = fresh.name.clone();
        }
        Ok(saved.clone())
    })?;

    // Re-check after the browser flow: the user may have switched accounts in
    // another terminal while signing in.
    let is_active = store::read_active_credential()?
        .and_then(|credential| credential.email())
        .or_else(|| ctx.active_email.clone())
        .map(|email| email.eq_ignore_ascii_case(&saved.email))
        .unwrap_or(false);
    let switched = if is_active {
        Some(accounts::switch_to(
            &saved.email,
            &config,
            true,
            cli.restart,
            &progress_fn(cli.json),
        )?)
    } else {
        None
    };
    ui::clear_progress(cli.json);

    if cli.json {
        let mut value = json!({
            "refreshed": true,
            "email": saved.email,
            "label": saved.display_label(),
            "name": saved.name,
        });
        if let Some(outcome) = &switched {
            value["switch"] = serde_json::to_value(outcome)?;
        }
        print_json(&value)?;
    } else if let Some(outcome) = &switched {
        render::print_switch(outcome);
    } else {
        ui::status(
            ui::Level::Ok,
            format!("Refreshed {} <{}>", label.bold(), target.email.dimmed()),
        );
    }
    Ok(())
}

fn cmd_adopt(label: Option<&str>, cli: &Cli) -> Result<()> {
    let account = accounts::adopt_active(label)?;
    if cli.json {
        print_json(&json!({
            "email": account.email,
            "label": account.display_label(),
            "name": account.name,
        }))?;
    } else {
        ui::status(
            ui::Level::Ok,
            format!(
                "Saved {} ({})",
                account.display_label().bold(),
                account.email.dimmed()
            ),
        );
    }
    Ok(())
}

fn cmd_remove(account: &str, yes: bool, cli: &Cli) -> Result<()> {
    let target = accounts::find_account(account)?;
    if !yes {
        if cli.json || !io::stdin().is_terminal() {
            bail!("pass --yes to remove an account in a non-interactive shell");
        }
        let answer = util::select_with_prompt(&format!(
            "Remove {} <{}>? [y/N]: ",
            target.display_label().bold(),
            target.email.dimmed()
        ))?;
        if !matches!(answer.as_str(), "y" | "Y" | "yes" | "YES") {
            println!("Cancelled.");
            return Ok(());
        }
    }
    let removed = accounts::remove_account(&target.email)?;
    if cli.json {
        print_json(&json!({
            "removed": true,
            "email": removed.email,
            "label": removed.display_label(),
        }))?;
    } else {
        ui::status(
            ui::Level::Ok,
            format!(
                "Removed {} ({})",
                removed.display_label().bold(),
                removed.email.dimmed()
            ),
        );
    }
    Ok(())
}

fn cmd_rename(account: &str, label: &str, cli: &Cli) -> Result<()> {
    let renamed = accounts::rename_account(account, label)?;
    if cli.json {
        print_json(&json!({
            "email": renamed.email,
            "label": renamed.label,
        }))?;
    } else {
        ui::status(
            ui::Level::Ok,
            format!(
                "Renamed {} to {}",
                renamed.email.dimmed(),
                renamed.display_label().bold()
            ),
        );
    }
    Ok(())
}

fn cmd_reload(cli: &Cli) -> Result<()> {
    let config = store::load_config()?;
    let progress = progress_fn(cli.json);
    match accounts::reload_ui(&config, &progress) {
        Ok(outcome) => {
            ui::clear_progress(cli.json);
            if cli.json {
                print_json(&json!({
                    "reloaded": true,
                    "mode": match outcome.mode {
                        accounts::ReloadMode::Window => "window",
                        accounts::ReloadMode::LanguageServer => "language_server",
                    },
                    "email": outcome.email,
                    "label": outcome.label,
                }))?;
            } else {
                render::print_reload(&outcome);
            }
            Ok(())
        }
        Err(e) => {
            ui::clear_progress(cli.json);
            Err(e)
        }
    }
}

fn cmd_switch(account: &str, cli: &Cli) -> Result<()> {
    let mut config = store::load_config()?;
    if cli.no_ui_reload {
        config.ui_reload = false;
    }
    let progress = progress_fn(cli.json);
    match accounts::switch_to(account, &config, cli.force, cli.restart, &progress) {
        Ok(outcome) => {
            ui::clear_progress(cli.json);
            if cli.json {
                print_json(&outcome)?;
            } else {
                render::print_switch(&outcome);
            }
            Ok(())
        }
        Err(e) => {
            ui::clear_progress(cli.json);
            Err(e)
        }
    }
}

fn cmd_watch_dashboard(interval: Duration, cli: &Cli) -> Result<()> {
    let interactive = io::stdout().is_terminal();
    let ctx = accounts::load_context()?;
    let query = filter_query(cli);
    let mut views = accounts::cached_views(&ctx);
    let mut error: Option<String>;

    if !interactive {
        println!();
        println!(
            "Watching quotas every {}... (Ctrl+C to stop)",
            humantime::format_duration(interval)
        );
    }

    loop {
        if interactive {
            let daemon = util::current_daemon();
            print_watch_frame(
                &views,
                util::find_app_pid().is_some(),
                daemon.as_ref().map(|d| d.ls_version.as_str()),
                daemon.as_ref().map(|d| d.http_port),
                Some("refreshing quotas..."),
                render::ViewOptions {
                    filter: query,
                    force_compact: cli.compact,
                    ready_first: ready_first(cli),
                },
            );
        }

        match accounts::list_views(true, false) {
            Ok(out) => {
                views = out.views;
                error = None;
            }
            Err(e) => error = Some(format!("{e:#}")),
        }

        let next = Instant::now() + interval;
        if interactive {
            loop {
                let remaining = next.saturating_duration_since(Instant::now());
                let secs = remaining.as_secs() + if remaining.subsec_nanos() > 0 { 1 } else { 0 };
                let daemon = util::current_daemon();
                let mut footer = format!("next refresh in {secs}s · Ctrl+C to stop");
                if let Some(error) = &error {
                    footer.push_str(&format!(
                        " · refresh failed: {}",
                        util::truncate_display(error, 60)
                    ));
                }
                print_watch_frame(
                    &views,
                    util::find_app_pid().is_some(),
                    daemon.as_ref().map(|d| d.ls_version.as_str()),
                    daemon.as_ref().map(|d| d.http_port),
                    Some(&footer),
                    render::ViewOptions {
                        filter: query,
                        force_compact: cli.compact,
                        ready_first: ready_first(cli),
                    },
                );
                if remaining.is_zero() {
                    break;
                }
                std::thread::sleep(remaining.min(Duration::from_secs(1)));
            }
        } else {
            let daemon = util::current_daemon();
            let mut footer = format!(
                "next refresh in {} · Ctrl+C to stop",
                humantime::format_duration(interval)
            );
            if let Some(error) = &error {
                footer.push_str(&format!(
                    " · refresh failed: {}",
                    util::truncate_display(error, 60)
                ));
            }
            render::print_dashboard(
                &views,
                util::find_app_pid().is_some(),
                daemon.as_ref().map(|d| d.ls_version.as_str()),
                daemon.as_ref().map(|d| d.http_port),
                Some(&footer),
                render::ViewOptions {
                    filter: query,
                    force_compact: cli.compact,
                    ready_first: ready_first(cli),
                },
            );
            std::thread::sleep(interval);
        }
    }
}

fn print_watch_frame(
    views: &[AccountView],
    app_running: bool,
    daemon_version: Option<&str>,
    daemon_port: Option<u16>,
    footer: Option<&str>,
    options: render::ViewOptions<'_>,
) {
    print!("\x1b[H");
    for line in render::dashboard_lines(
        views,
        app_running,
        daemon_version,
        daemon_port,
        footer,
        options,
    ) {
        println!("{line}\x1b[K");
    }
    print!("\x1b[J");
    let _ = io::stdout().flush();
}

fn cmd_watch(interval: Option<&str>, once: bool, cli: &Cli) -> Result<()> {
    let config = store::load_config()?;
    let duration = match interval {
        Some(value) => util::parse_human_duration(value)?,
        None => config.poll_interval(),
    };
    if duration.is_zero() {
        bail!("the monitor interval must be greater than zero");
    }
    accounts::watch(&config, duration, once, filter_query(cli))
}

fn cmd_log(account: Option<&str>, since: &str, limit: usize, cli: &Cli) -> Result<()> {
    let duration = util::parse_human_duration(since)?;
    let since_ts = history::since_from_duration(duration);
    let vault = store::read_vault()?;
    let account_email = account.and_then(|q| {
        model::resolve_index(&vault.accounts, q)
            .ok()
            .map(|i| vault.accounts[i].email.clone())
    });
    let filter = account_email.as_deref().or(account);
    let rows = history::recent(filter, since_ts, limit)?;
    let labels: std::collections::HashMap<String, String> = vault
        .accounts
        .iter()
        .map(|a| (a.email.to_lowercase(), a.display_label()))
        .collect();
    if cli.json {
        print_json(&json!({
            "since": since_ts,
            "rows": rows.iter().map(|r| json!({
                "ts": r.ts,
                "account": r.account,
                "label": labels.get(&r.account.to_lowercase()).cloned().unwrap_or_else(|| r.account.clone()),
                "group": r.group,
                "bucket": r.bucket,
                "remaining": r.remaining,
                "reset_time": r.reset_time,
            })).collect::<Vec<_>>()
        }))?;
        return Ok(());
    }
    if rows.is_empty() {
        println!();
        println!("  No history yet.");
        println!(
            "  Run {} or {} to start recording.",
            "ag -w".bold(),
            "ag list --refresh".bold()
        );
        println!();
        return Ok(());
    }
    println!();
    println!("  {}", "Quota history".bold());
    println!("  {}", "----------------------------------------".dimmed());
    for row in &rows {
        let label = labels
            .get(&row.account.to_lowercase())
            .cloned()
            .unwrap_or_else(|| row.account.clone());
        let reset = row
            .reset_time
            .as_deref()
            .and_then(util::reset_parts)
            .map(|(rel, _)| format!("  resets {rel}"))
            .unwrap_or_default();
        println!(
            "  {}  {}  {} | {}  {:>3}%{}",
            util::local_short(
                chrono::Utc
                    .timestamp_opt(row.ts, 0)
                    .single()
                    .unwrap_or_else(chrono::Utc::now)
            ),
            util::pad_display(&label, 16),
            util::pad_display(&render::group_short(&row.group), 8),
            util::pad_display(&render::bucket_short(&row.bucket), 8),
            util::pct(row.remaining),
            reset.dimmed()
        );
    }
    println!();
    Ok(())
}

fn cmd_onboarding(action: Option<OnboardingAction>, cli: &Cli) -> Result<()> {
    let mut config = store::load_config()?;
    if let Some(action) = action {
        let enabled = matches!(action, OnboardingAction::On);
        config.skip_onboarding = enabled;
        config.config_version = model::CONFIG_VERSION;
        store::save_config(&config)?;
        if cli.json {
            print_json(&json!({"skip_onboarding": enabled}))?;
        } else if enabled {
            ui::status(
                ui::Level::Ok,
                "ag will mark the terms modal as seen on switches",
            );
        } else {
            ui::status(
                ui::Level::Ok,
                "ag will no longer mark the terms modal as seen",
            );
        }
        return Ok(());
    }

    if cli.json {
        print_json(&json!({"skip_onboarding": config.skip_onboarding}))?;
    } else if config.skip_onboarding {
        ui::status(ui::Level::Info, "onboarding marking is on");
        ui::hint("ag marks the terms modal as seen · ag onboarding off to stop");
    } else {
        ui::status(ui::Level::Info, "onboarding marking is off");
        ui::hint("ag leaves the terms modal unchanged · ag onboarding on to enable");
    }
    Ok(())
}

fn cmd_doctor(cli: &Cli) -> Result<()> {
    let config = store::load_config()?;
    let state = store::load_state().unwrap_or_default();
    let lines = accounts::doctor(&config, &state);
    if cli.json {
        print_json(&json!({
            "lines": lines.iter().map(|l| json!({
                "level": match l.level {
                    DoctorLevel::Good => "good",
                    DoctorLevel::Warn => "warn",
                    DoctorLevel::Bad => "bad",
                    DoctorLevel::Info => "info",
                },
                "title": l.title,
                "detail": l.detail,
            })).collect::<Vec<_>>()
        }))?;
    } else {
        render::print_doctor(&lines);
    }
    Ok(())
}

fn cmd_update(check: bool, force: bool, cli: &Cli) -> Result<()> {
    let outcome = update::run(check, force)?;
    if cli.json {
        print_json(&outcome)?;
    } else if outcome.updated && outcome.current == outcome.latest {
        ui::status(
            ui::Level::Ok,
            format!("Reinstalled ag {}", outcome.latest.bold()),
        );
    } else if outcome.updated {
        ui::status(
            ui::Level::Ok,
            format!(
                "Updated ag {} -> {}",
                outcome.current.dimmed(),
                outcome.latest.bold()
            ),
        );
    } else if outcome.update_available {
        println!(
            "ag {} is available (current {}). Run `ag update` to install.",
            outcome.latest.bold(),
            outcome.current.dimmed()
        );
    } else {
        println!("ag {} is up to date.", outcome.current.bold());
    }
    Ok(())
}

fn cmd_uninstall(yes: bool, keep_data: bool, cli: &Cli) -> Result<()> {
    let binary = uninstall::binary_path()?;
    if !yes {
        if cli.json || !io::stdin().is_terminal() {
            bail!("pass --yes to uninstall in a non-interactive shell");
        }
        let prompt = if keep_data {
            format!(
                "Remove {}? Saved accounts and history will be kept. [y/N]: ",
                binary.display()
            )
        } else {
            "Uninstall ag and delete saved accounts, config, and history?\n\
             Antigravity stays signed in. [y/N]: "
                .to_string()
        };
        let answer = util::select_with_prompt(&prompt)?;
        if !matches!(answer.as_str(), "y" | "Y" | "yes" | "YES") {
            println!("Cancelled.");
            return Ok(());
        }
    }

    let outcome = uninstall::run(keep_data)?;
    if cli.json {
        print_json(&outcome)?;
        return Ok(());
    }

    ui::status(ui::Level::Ok, "Uninstalled ag");
    for path in &outcome.removed_paths {
        println!("  {} {}", "removed".dimmed(), path.display());
    }
    if outcome.kept_data {
        println!(
            "  {} saved accounts, config, cache, and history",
            "kept".dimmed()
        );
    } else {
        match outcome.keyring_entries_removed {
            0 => {}
            1 => println!("  {} 1 keyring entry", "removed".dimmed()),
            count => println!("  {} {count} keyring entries", "removed".dimmed()),
        }
    }
    for warning in &outcome.warnings {
        eprintln!("{} {}", "warning:".yellow().bold(), warning);
    }
    println!("  {} Antigravity stays signed in", "note:".blue().bold());
    Ok(())
}

fn cmd_logout(yes: bool, cli: &Cli) -> Result<()> {
    if !yes {
        if cli.json || !io::stdin().is_terminal() {
            bail!("pass --yes to sign out in a non-interactive shell");
        }
        let answer =
            util::select_with_prompt("Sign out of the active Antigravity account? [y/N]: ")?;
        if !matches!(answer.as_str(), "y" | "Y" | "yes" | "YES") {
            println!("Cancelled.");
            return Ok(());
        }
    }
    let email = accounts::logout()?;
    if cli.json {
        print_json(&json!({"logged_out": true, "email": email}))?;
    } else {
        ui::status(
            ui::Level::Ok,
            format!(
                "Signed out{}",
                email
                    .map(|e| format!(" of {e}"))
                    .unwrap_or_default()
                    .dimmed()
            ),
        );
    }
    Ok(())
}

fn view_json(view: &AccountView) -> Value {
    let (token_status, token_level) = view.token_status();
    json!({
        "number": view.number,
        "email": view.email,
        "label": view.label,
        "name": view.name,
        "active": view.active,
        "saved": view.saved,
        "tier": view.tier,
        "quota": view.quota,
        "models": view.models,
        "credits": view.credits,
        "fetched_at": view.fetched_at,
        "fetched_at_iso": view.fetched_at.and_then(|ts| chrono::DateTime::from_timestamp(ts, 0)).map(|d| d.to_rfc3339()),
        "updated": view.updated(),
        "error": view.error,
        "reauth_required": view.reauth_required,
        "token_expires_at": view.token_expires_at,
        "refresh_token_present": view.refresh_token_present,
        "token_status": token_status,
        "token_level": match token_level {
            model::TokenLevel::Good => "good",
            model::TokenLevel::Warn => "warn",
            model::TokenLevel::Bad => "bad",
        },
    })
}

fn accounts_json(views: &[AccountView], app_running: bool, version: String) -> Value {
    json!({
        "accounts": views.iter().map(view_json).collect::<Vec<_>>(),
        "app_running": app_running,
        "antigravity_version": version,
        "active": views.iter().find(|v| v.active).map(|v| v.email.clone()),
    })
}

fn print_json(value: &impl serde::Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn progress_fn(json: bool) -> impl Fn(&str) {
    let enabled = !json && io::stdout().is_terminal();
    move |msg: &str| {
        if enabled {
            print!("\r\x1b[K  {}", msg.dimmed());
            let _ = io::stdout().flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_prompt_stops_on_eof_and_q() {
        assert!(!many_continue(None));
        assert!(!many_continue(Some("q")));
        assert!(!many_continue(Some("Q")));
        assert!(many_continue(Some("")));
        assert!(many_continue(Some("y")));
    }

    #[test]
    fn json_includes_the_account_number() {
        let view = AccountView {
            number: 7,
            email: "alice@work.example".into(),
            label: "alice".into(),
            ..AccountView::default()
        };
        assert_eq!(view_json(&view)["number"], 7);
    }

    #[test]
    fn filtering_keeps_original_account_numbers() {
        let views = vec![
            AccountView {
                number: 1,
                email: "alice@home.example".into(),
                label: "alice".into(),
                ..AccountView::default()
            },
            AccountView {
                number: 2,
                email: "bob@work.example".into(),
                label: "bob-work".into(),
                ..AccountView::default()
            },
        ];
        let filtered = apply_filter(views, Some("work"));
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].number, 2);
        assert_eq!(filtered[0].email, "bob@work.example");
    }
}
