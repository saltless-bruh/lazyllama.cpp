//! The `saltnitor` command line (REQ-CLI-001…005): one binary, subcommands, exit codes.
pub mod args;
pub mod config_check;
pub mod output;

pub use args::{Cli, Command, ConfigCmd};
pub use output::Exit;

/// Run the parsed command line and return its exit code.
pub async fn run(mut cli: Cli) -> Exit {
    let Some(command) = cli.command.take() else {
        return all_in_one(cli).await;
    };
    match command {
        Command::Daemon { allow_root } => {
            crate::daemon::run(cli, crate::daemon::DaemonOpts { allow_root }).await
        }
        // Transitional (Task 1 ruling): the v0.2 start-up until the TUI client (T3.6).
        Command::Tui => all_in_one(cli).await,
        Command::Config(ConfigCmd::Check) => config_check::run(cli.config.as_deref(), cli.json),
        Command::Config(ConfigCmd::Migrate(_)) => output::not_available("config migrate"),
        Command::Config(ConfigCmd::Reload(_)) => output::not_available("config reload"),
        Command::Status => output::not_available("status"),
        Command::Model(_) => output::not_available("model"),
        Command::Profile(_) => output::not_available("profile"),
        Command::Service(_) => output::not_available("service"),
        Command::Process(_) => output::not_available("process"),
        Command::Runtime(_) => output::not_available("runtime"),
        Command::Bench(_) => output::not_available("bench"),
        Command::Trace(_) => output::not_available("trace"),
        Command::Tune(_) => output::not_available("tune"),
        Command::RuntimeGuard(a) => match crate::runtime::guard::parse(&a.rest) {
            Ok(g) => {
                std::process::exit(crate::runtime::guard::run(g).await);
            }
            Err(e) => {
                eprintln!("{e}");
                Exit::Usage
            }
        },
    }
}

async fn all_in_one(cli: Cli) -> Exit {
    match crate::startup::run(cli).await {
        Ok(()) => Exit::Ok,
        Err(e) => {
            eprintln!("saltnitor: {e}");
            Exit::Error
        }
    }
}
