mod accounts;
mod auth;
mod cdp;
mod model;
mod onboarding;
mod quota;
mod render;
mod store;
mod ui;
mod update;
mod util;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::io::{self, IsTerminal, Write};

use model::{SortBy, SortOrder};
use util::Styled;

#[derive(Parser)]
#[command(
    name = "ag",
    bin_name = "ag",
    version,
    about = "Fast account switcher and quota viewer for Antigravity",
    long_about = None,
    subcommand_precedence_over_arg = true,
    override_usage = "ag [OPTIONS] [ACCOUNT]\n       ag <COMMAND>",
    after_help = "Examples:\n  ag                    list accounts (auto-refreshes after 1m)\n  ag -r                 force refresh all quotas\n  ag -s                 sort by highest available quota\n  ag -s --asc           sort by lowest available quota\n  ag 1                  switch to account 1\n  ag rohit              switch by email prefix\n  ag rohit@gmail.com    switch by email\n  ag next               switch to the next account in order\n  ag add                add a Google account\n  ag add -m             add multiple accounts (q to finish)\n  ag remove 2           remove account 2 (alias: rm)\n  ag update             update ag to the latest release"
)]
struct Cli {
    /// Account to switch to: number, email, or unique email prefix
    #[arg(value_name = "ACCOUNT")]
    account: Option<String>,

    #[command(subcommand)]
    command: Option<Command>,

    /// Force refresh quotas even if cache is less than 1 minute old
    #[arg(short = 'r', long = "refresh")]
    refresh: bool,

    /// Sort order for listing (defaults to quota descending)
    #[arg(
        short = 's',
        long = "sort",
        value_enum,
        value_name = "BY",
        num_args = 0..=1,
        default_missing_value = "quota"
    )]
    sort: Option<SortBy>,

    /// Sort ascending
    #[arg(long = "asc", conflicts_with = "desc")]
    asc: bool,

    /// Sort descending
    #[arg(long = "desc", conflicts_with = "asc")]
    desc: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Switch to the next account in order
    Next {
        /// Order to cycle accounts in (defaults to quota descending)
        #[arg(
            short = 's',
            long = "sort",
            value_enum,
            value_name = "BY",
            num_args = 0..=1,
            default_missing_value = "quota"
        )]
        sort: Option<SortBy>,
        /// Sort ascending
        #[arg(long = "asc", conflicts_with = "desc")]
        asc: bool,
        /// Sort descending
        #[arg(long = "desc", conflicts_with = "asc")]
        desc: bool,
    },
    /// Add a Google account
    Add {
        /// Add multiple accounts in a row (press q to finish)
        #[arg(short = 'm', long = "many")]
        many: bool,
    },
    /// Remove a saved account
    #[command(alias = "rm")]
    Remove {
        /// Account number, email, or unique email prefix
        #[arg(value_name = "ACCOUNT")]
        account: String,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long = "yes")]
        yes: bool,
    },
    /// Update ag to the latest release
    Update,
}

fn main() {
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let cli = Cli::parse();
    let color = io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
    util::set_color_enabled(color);

    if let Err(e) = run(cli) {
        eprintln!("{} {e:#}", "error:".red().bold());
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
            Command::Next { sort, asc, desc } => {
                let sort = sort.unwrap_or(SortBy::Default);
                cmd_next(sort, resolve_order(sort, asc, desc))
            }
            Command::Add { many } => cmd_add(many),
            Command::Remove { account, yes } => cmd_remove(&account, yes),
            Command::Update => cmd_update(),
        };
    }

    if let Some(account) = cli.account.clone() {
        return cmd_switch(&account);
    }

    cmd_list(&cli)
}

fn cmd_list(cli: &Cli) -> Result<()> {
    let ctx = accounts::load_context()?;
    let sort = cli.sort.unwrap_or(SortBy::Default);
    let options = render::ViewOptions {
        sort,
        order: resolve_order(sort, cli.asc, cli.desc),
        spinner_frame: 0,
    };
    let interactive = io::stdout().is_terminal();
    let mut rendered_lines: usize = 0;
    let mut spinner_frame: usize = 0;

    let out = accounts::refresh_views_streaming(&ctx, cli.refresh, |views, pending| {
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
        redraw_in_place(&lines, &mut rendered_lines);
    })?;

    if !interactive {
        render::print_dashboard(&out.views, options);
    }

    Ok(())
}

/// Redraws a block of lines in place without clearing terminal scrollback.
fn redraw_in_place(lines: &[String], prev_count: &mut usize) {
    let mut stdout = io::stdout().lock();
    if *prev_count > 0 {
        let _ = write!(stdout, "\x1b[{}A\r", *prev_count);
    }
    for line in lines {
        let _ = writeln!(stdout, "{line}\x1b[K");
    }
    if lines.len() < *prev_count {
        let _ = write!(stdout, "\x1b[J");
    }
    let _ = stdout.flush();
    *prev_count = lines.len();
}

fn cmd_switch(account: &str) -> Result<()> {
    let config = store::load_config()?;
    let progress = progress_fn();
    match accounts::switch_to(account, &config, false, false, &progress) {
        Ok(outcome) => {
            ui::clear_progress();
            render::print_switch(&outcome);
            Ok(())
        }
        Err(e) => {
            ui::clear_progress();
            Err(e)
        }
    }
}

fn cmd_next(sort: SortBy, order: SortOrder) -> Result<()> {
    let ctx = accounts::load_context()?;
    let views = accounts::cached_views(&ctx);
    let target_email = accounts::next_account_email(&views, sort, order)?;
    cmd_switch(&target_email)
}

fn cmd_add(many: bool) -> Result<()> {
    let ctx = accounts::load_context()?;
    loop {
        let account = auth::add_account(&ctx.config, None, true)
            .context("adding the Google account failed")?;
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

        if !many || !io::stdin().is_terminal() {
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

fn cmd_remove(account: &str, yes: bool) -> Result<()> {
    let target = accounts::find_account(account)?;
    if !yes {
        if !io::stdin().is_terminal() {
            bail!("pass --yes (-y) to remove an account in a non-interactive shell");
        }
        let answer = util::select_with_prompt(&format!("Remove {}? [y/N]: ", target.email.bold()))?;
        if !matches!(answer.as_str(), "y" | "Y" | "yes" | "YES") {
            println!("Cancelled.");
            return Ok(());
        }
    }
    let removed = accounts::remove_account(&target.email)?;
    ui::status(ui::Level::Ok, format!("Removed {}", removed.email.bold()));
    Ok(())
}

fn cmd_update() -> Result<()> {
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
        println!("ag {} is up to date.", outcome.current.bold());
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
    fn many_prompt_stops_on_eof_and_q() {
        assert!(!many_continue(None));
        assert!(!many_continue(Some("q")));
        assert!(!many_continue(Some("Q")));
        assert!(many_continue(Some("")));
        assert!(many_continue(Some("y")));
    }

    #[test]
    fn cli_parses_standard_flags_and_commands() {
        let cli = Cli::try_parse_from(["ag", "-s", "quota", "--asc"]).unwrap();
        assert_eq!(cli.sort, Some(SortBy::Quota));
        assert_eq!(
            resolve_order(cli.sort.unwrap(), cli.asc, cli.desc),
            SortOrder::Asc
        );

        let cli = Cli::try_parse_from(["ag", "-s"]).unwrap();
        assert_eq!(cli.sort, Some(SortBy::Quota));
        assert_eq!(
            resolve_order(cli.sort.unwrap(), cli.asc, cli.desc),
            SortOrder::Desc
        );

        let cli = Cli::try_parse_from(["ag", "-s", "--asc"]).unwrap();
        assert_eq!(cli.sort, Some(SortBy::Quota));
        assert_eq!(
            resolve_order(cli.sort.unwrap(), cli.asc, cli.desc),
            SortOrder::Asc
        );

        let cli = Cli::try_parse_from(["ag", "-s", "-r"]).unwrap();
        assert_eq!(cli.sort, Some(SortBy::Quota));
        assert!(cli.refresh);

        let cli = Cli::try_parse_from(["ag", "--sort", "quota"]).unwrap();
        assert_eq!(cli.sort, Some(SortBy::Quota));
        assert_eq!(
            resolve_order(cli.sort.unwrap(), cli.asc, cli.desc),
            SortOrder::Desc
        );

        let cli = Cli::try_parse_from(["ag", "next", "-s"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Next {
                sort: Some(SortBy::Quota),
                ..
            })
        ));

        let cli = Cli::try_parse_from(["ag", "rohit"]).unwrap();
        assert_eq!(cli.account.as_deref(), Some("rohit"));
        assert!(cli.command.is_none());

        let cli = Cli::try_parse_from(["ag", "next", "-s", "quota"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Next {
                sort: Some(SortBy::Quota),
                ..
            })
        ));

        let cli = Cli::try_parse_from(["ag", "add", "-m"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Add { many: true })));

        let cli = Cli::try_parse_from(["ag", "rm", "2", "-y"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Remove { yes: true, .. })
        ));

        let cli = Cli::try_parse_from(["ag", "update"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Update)));

        assert!(Cli::try_parse_from(["ag", "--json"]).is_err());
        assert!(Cli::try_parse_from(["ag", "--no-color"]).is_err());
        assert!(Cli::try_parse_from(["ag", "-s", "gemini"]).is_err());
        assert!(Cli::try_parse_from(["ag", "add", "--via-cli"]).is_err());
        assert!(Cli::try_parse_from(["ag", "update", "-c"]).is_err());
        assert!(Cli::try_parse_from(["ag", "update", "-f"]).is_err());
    }
}
