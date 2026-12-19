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
use std::io::{self, IsTerminal, Write};

use model::{SortBy, SortOrder};
use util::Styled;

const HELP_MAIN: &str = "\
Fast account switcher and quota viewer for Antigravity

Usage: ag [OPTIONS] [ACCOUNT]
       ag <COMMAND>

Commands:
  next    Switch to the next account in order
  add     Add a Google account
  remove  Remove a saved account [aliases: rm]
  update  Update ag to the latest release

Arguments:
  [ACCOUNT]  Account to switch to: number, email, or unique email prefix

Options:
  -r, --refresh      Force refresh quotas even if cache is less than 1 minute old
  -s, --sort [<BY>]  Sort order for listing (defaults to quota descending) [possible values: quota]
      --asc          Sort ascending
      --desc         Sort descending
  -h, --help         Print help
  -V, --version      Print version

Examples:
  ag                    list accounts (auto-refreshes after 1m)
  ag -r                 force refresh all quotas
  ag -s                 sort by highest available quota
  ag -s --asc           sort by lowest available quota
  ag 1                  switch to account 1
  ag rohit              switch by email prefix
  ag rohit@gmail.com    switch by email
  ag next               switch to the next account in order
  ag add                add a Google account
  ag add -m             add multiple accounts (q to finish)
  ag remove 2           remove account 2 (alias: rm)
  ag update             update ag to the latest release";

const HELP_NEXT: &str = "\
Switch to the next account in order

Usage: ag next [OPTIONS]

Options:
  -s, --sort [<BY>]  Order to cycle accounts in (defaults to quota descending) [possible values: quota]
      --asc          Sort ascending
      --desc         Sort descending
  -h, --help         Print help";

const HELP_ADD: &str = "\
Add a Google account

Usage: ag add [OPTIONS]

Options:
  -m, --many  Add multiple accounts in a row (press q to finish)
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

struct Cli {
    account: Option<String>,
    command: Option<Command>,
    refresh: bool,
    sort: Option<SortBy>,
    asc: bool,
    desc: bool,
}

enum Command {
    Next {
        sort: Option<SortBy>,
        asc: bool,
        desc: bool,
    },
    Add {
        many: bool,
    },
    Remove {
        account: String,
        yes: bool,
    },
    Update,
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

impl Cli {
    fn try_parse_from<I, S>(iter: I) -> std::result::Result<Self, ParseExit>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let args: Vec<String> = iter.into_iter().map(Into::into).skip(1).collect();
        if let Some(first) = args.first().map(String::as_str) {
            match first {
                "next" => return parse_next(&args[1..]),
                "add" => return parse_add(&args[1..]),
                "remove" | "rm" => return parse_remove(&args[1..]),
                "update" => return parse_update(&args[1..]),
                "help" => {
                    let text = match args.get(1).map(String::as_str) {
                        Some("next") => HELP_NEXT,
                        Some("add") => HELP_ADD,
                        Some("remove" | "rm") => HELP_REMOVE,
                        Some("update") => HELP_UPDATE,
                        _ => HELP_MAIN,
                    };
                    return Err(ParseExit::Help(text));
                }
                _ => {}
            }
        }

        let mut account = None;
        let mut refresh = false;
        let mut sort = None;
        let mut asc = false;
        let mut desc = false;
        let mut i = 0;
        while i < args.len() {
            let arg = args[i].as_str();
            if let Some(val) = arg.strip_prefix("--sort=") {
                sort = Some(parse_sort_value(val)?);
                i += 1;
                continue;
            }
            match arg {
                "-h" | "--help" => return Err(ParseExit::Help(HELP_MAIN)),
                "-V" | "--version" => return Err(ParseExit::Version),
                "-r" | "--refresh" => refresh = true,
                "--asc" => {
                    if desc {
                        return Err(ParseExit::Error(
                            "the argument '--asc' cannot be used with '--desc'".into(),
                        ));
                    }
                    asc = true;
                }
                "--desc" => {
                    if asc {
                        return Err(ParseExit::Error(
                            "the argument '--desc' cannot be used with '--asc'".into(),
                        ));
                    }
                    desc = true;
                }
                "-s" | "--sort" => {
                    if let Some(next) = args.get(i + 1)
                        && !next.starts_with('-')
                    {
                        sort = Some(parse_sort_value(next)?);
                        i += 1;
                    } else {
                        sort = Some(SortBy::Quota);
                    }
                }
                "--" => {
                    if let Some(next) = args.get(i + 1) {
                        if account.is_some() {
                            return Err(ParseExit::Error(format!("unexpected argument '{next}'")));
                        }
                        account = Some(next.clone());
                        if args.len() > i + 2 {
                            return Err(ParseExit::Error(format!(
                                "unexpected argument '{}'",
                                args[i + 2]
                            )));
                        }
                    }
                    break;
                }
                other if other.starts_with('-') => {
                    return Err(ParseExit::Error(format!("unexpected argument '{other}'")));
                }
                other => {
                    if account.is_some() {
                        return Err(ParseExit::Error(format!("unexpected argument '{other}'")));
                    }
                    account = Some(other.to_string());
                }
            }
            i += 1;
        }
        Ok(Self {
            account,
            command: None,
            refresh,
            sort,
            asc,
            desc,
        })
    }

    fn parse() -> Self {
        match Self::try_parse_from(std::env::args()) {
            Ok(cli) => cli,
            Err(ParseExit::Help(text)) => {
                println!("{text}");
                std::process::exit(0);
            }
            Err(ParseExit::Version) => {
                println!("ag {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            Err(ParseExit::Error(msg)) => {
                eprintln!("error: {msg}\n\nFor more information, try '--help'.");
                std::process::exit(2);
            }
        }
    }
}

fn parse_next(args: &[String]) -> std::result::Result<Cli, ParseExit> {
    let mut sort = None;
    let mut asc = false;
    let mut desc = false;
    let mut i = 0;
    while i < args.len() {
        if let Some(val) = args[i].strip_prefix("--sort=") {
            sort = Some(parse_sort_value(val)?);
            i += 1;
            continue;
        }
        match args[i].as_str() {
            "-h" | "--help" => return Err(ParseExit::Help(HELP_NEXT)),
            "--asc" => {
                if desc {
                    return Err(ParseExit::Error(
                        "the argument '--asc' cannot be used with '--desc'".into(),
                    ));
                }
                asc = true;
            }
            "--desc" => {
                if asc {
                    return Err(ParseExit::Error(
                        "the argument '--desc' cannot be used with '--asc'".into(),
                    ));
                }
                desc = true;
            }
            "-s" | "--sort" => {
                if let Some(next) = args.get(i + 1)
                    && !next.starts_with('-')
                {
                    sort = Some(parse_sort_value(next)?);
                    i += 1;
                } else {
                    sort = Some(SortBy::Quota);
                }
            }
            other => return Err(ParseExit::Error(format!("unexpected argument '{other}'"))),
        }
        i += 1;
    }
    Ok(Cli {
        account: None,
        command: Some(Command::Next { sort, asc, desc }),
        refresh: false,
        sort: None,
        asc: false,
        desc: false,
    })
}

fn parse_add(args: &[String]) -> std::result::Result<Cli, ParseExit> {
    let mut many = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return Err(ParseExit::Help(HELP_ADD)),
            "-m" | "--many" => many = true,
            other => return Err(ParseExit::Error(format!("unexpected argument '{other}'"))),
        }
    }
    Ok(Cli {
        account: None,
        command: Some(Command::Add { many }),
        refresh: false,
        sort: None,
        asc: false,
        desc: false,
    })
}

fn parse_remove(args: &[String]) -> std::result::Result<Cli, ParseExit> {
    let mut account = None;
    let mut yes = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return Err(ParseExit::Help(HELP_REMOVE)),
            "-y" | "--yes" => yes = true,
            other if other.starts_with('-') => {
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
        account: None,
        command: Some(Command::Remove { account, yes }),
        refresh: false,
        sort: None,
        asc: false,
        desc: false,
    })
}

fn parse_update(args: &[String]) -> std::result::Result<Cli, ParseExit> {
    if let Some(arg) = args.first() {
        match arg.as_str() {
            "-h" | "--help" => return Err(ParseExit::Help(HELP_UPDATE)),
            other => return Err(ParseExit::Error(format!("unexpected argument '{other}'"))),
        }
    }
    Ok(Cli {
        account: None,
        command: Some(Command::Update),
        refresh: false,
        sort: None,
        asc: false,
        desc: false,
    })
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
        assert!(matches!(
            cli.command,
            Some(Command::Next {
                sort: Some(SortBy::Quota),
                ..
            })
        ));

        let cli = Cli::try_parse_from(["ag", "rohit"]).ok().unwrap();
        assert_eq!(cli.account.as_deref(), Some("rohit"));
        assert!(cli.command.is_none());

        let cli = Cli::try_parse_from(["ag", "next", "-s", "quota"])
            .ok()
            .unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Next {
                sort: Some(SortBy::Quota),
                ..
            })
        ));

        let cli = Cli::try_parse_from(["ag", "add", "-m"]).ok().unwrap();
        assert!(matches!(cli.command, Some(Command::Add { many: true })));

        let cli = Cli::try_parse_from(["ag", "rm", "2", "-y"]).ok().unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Remove { yes: true, .. })
        ));

        let cli = Cli::try_parse_from(["ag", "update"]).ok().unwrap();
        assert!(matches!(cli.command, Some(Command::Update)));

        assert!(Cli::try_parse_from(["ag", "--json"]).is_err());
        assert!(Cli::try_parse_from(["ag", "--no-color"]).is_err());
        assert!(Cli::try_parse_from(["ag", "-s", "gemini"]).is_err());
        assert!(Cli::try_parse_from(["ag", "add", "--via-cli"]).is_err());
        assert!(Cli::try_parse_from(["ag", "update", "-c"]).is_err());
        assert!(Cli::try_parse_from(["ag", "update", "-f"]).is_err());
    }
}
