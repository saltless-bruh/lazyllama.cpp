//! The command tree (REQ-CLI-001). Global flags override `config.toml`.
use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

/// Saltnitor: hardware-aware control plane for local llama.cpp inference.
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Print JSON only (REQ-CLI-002).
    #[arg(long, global = true)]
    pub json: bool,

    #[arg(short, long, global = true)]
    pub port: Option<u16>,

    #[arg(long, global = true)]
    pub host: Option<String>,

    #[arg(short, long, global = true)]
    pub service_name: Option<String>,

    /// Config file to load (default: $XDG_CONFIG_HOME/saltnitor/config.toml, then ~/.config/...).
    #[arg(long, value_name = "FILE", global = true)]
    pub config: Option<PathBuf>,
}

/// Arguments of a command whose feature arrives in a later phase; accepted, then refused.
#[derive(Args, Debug, Clone, Default)]
pub struct Later {
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
    pub rest: Vec<String>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Run the headless daemon (proxy, state, runtime).
    Daemon {
        /// Allow running as root (REQ-SEC-010/AC2).
        #[arg(long)]
        allow_root: bool,
    },
    /// Open the terminal UI (the default).
    Tui,
    /// Show daemon status.
    Status,
    /// Configuration commands.
    #[command(subcommand)]
    Config(ConfigCmd),
    /// Model commands.
    Model(Later),
    /// Profile commands.
    Profile(Later),
    /// Runtime lifecycle commands.
    Service(Later),
    /// Process inspection and signals.
    Process(Later),
    /// Runtime channels.
    Runtime(Later),
    /// Benchmarks.
    Bench(Later),
    /// Trace a profile.
    Trace(Later),
    /// Tuning.
    Tune(Later),
    /// Internal: owns the runtime process group for the daemon.
    #[command(hide = true)]
    RuntimeGuard(Later),
}

#[derive(Subcommand, Debug)]
pub enum ConfigCmd {
    /// Validate the config and print the effective values, secrets redacted (REQ-CFG-013).
    Check,
    /// Convert a v1 config to v2.
    Migrate(Later),
    /// Ask the daemon to reload its config.
    Reload(Later),
}
