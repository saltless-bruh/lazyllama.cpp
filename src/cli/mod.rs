//! The `lazyllama` command line (REQ-CLI-001…005): one binary, subcommands, exit codes.
pub mod args;
pub mod catalog;
pub mod config_check;
pub mod config_migrate;
pub mod control;
pub mod output;
pub mod profile_cmd;
pub mod runtime_cmd;
pub mod session;
pub mod status;

pub use args::{Cli, Command, ConfigCmd};
pub use output::Exit;

/// Run the parsed command line and return its exit code.
pub async fn run(mut cli: Cli) -> Exit {
    let Some(command) = cli.command.take() else {
        return crate::tui::run::run_client(cli).await;
    };
    match command {
        Command::Daemon { allow_root } => {
            crate::daemon::run(cli, crate::daemon::DaemonOpts { allow_root }).await
        }
        Command::Tui => crate::tui::run::run_client(cli).await,
        Command::Config(ConfigCmd::Check) => {
            config_check::run(cli.config.as_deref(), cli.json).await
        }
        Command::Config(ConfigCmd::Migrate(a)) => {
            config_migrate::run(cli.config.as_deref(), a.router_ini.as_deref(), cli.json).await
        }
        Command::Config(ConfigCmd::Reload) => {
            control::config_reload(cli.config.as_deref(), cli.json).await
        }
        Command::Status => status::run(cli.config.as_deref(), cli.json).await,
        Command::Model(c) => catalog::model(c, cli.config.as_deref(), cli.json).await,
        Command::Profile(c) => catalog::profile(c, cli.config.as_deref(), cli.json).await,
        Command::Service(c) => control::service(c, cli.config.as_deref(), cli.json).await,
        Command::Process(c) => control::process(c, cli.config.as_deref(), cli.json).await,
        Command::Runtime(c) => runtime_cmd::run(c, cli.config.as_deref(), cli.json).await,
        Command::Bench(_) => output::not_available("bench", cli.json),
        Command::Trace(_) => output::not_available("trace", cli.json),
        Command::Tune(_) => output::not_available("tune", cli.json),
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
