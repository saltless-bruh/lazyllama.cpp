//! The command tree (REQ-CLI-001). Global flags override `config.toml`.
use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

/// LazyLlama: hardware-aware control plane for local llama.cpp inference.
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

    /// Config file to load (default: $XDG_CONFIG_HOME/lazyllama/config.toml, then ~/.config/...).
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
    #[command(subcommand)]
    Model(ModelCmd),
    /// Profile commands.
    #[command(subcommand)]
    Profile(ProfileCmd),
    /// Runtime lifecycle: the daemon's child in managed mode, the unit in external mode.
    #[command(subcommand)]
    Service(ServiceCmd),
    /// Process inspection and signals (exact PIDs, identity re-checked by the daemon).
    #[command(subcommand)]
    Process(ProcessCmd),
    /// Runtime channels.
    #[command(subcommand)]
    Runtime(RuntimeCmd),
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
    /// Convert a v1 config to v2 in place, keeping a numbered backup (REQ-CFG-010).
    Migrate(MigrateArgs),
    /// Ask the daemon to reload its config.
    Reload,
}

#[derive(Args, Debug, Clone, Default)]
pub struct MigrateArgs {
    /// The router preset INI to turn into profiles (default: the config's `router_ini`).
    #[arg(long, value_name = "PATH")]
    pub router_ini: Option<std::path::PathBuf>,
}

#[derive(Subcommand, Debug)]
pub enum ModelCmd {
    /// The models the daemon serves (`/v1/models`).
    List,
}

#[derive(Subcommand, Debug)]
pub enum ProfileCmd {
    /// Configured profiles.
    List,
    /// One profile as configured, with its resolved arguments.
    Show { id: String },
    /// Apply a profile: a model reload or a runtime restart, stated first.
    Apply {
        id: String,
        /// Cancel the active streams instead of waiting for them.
        #[arg(long)]
        force: bool,
    },
    /// Add a copy of a profile with every optimization off to the config.
    DeriveBaseline {
        id: String,
        /// The ID of the new profile.
        #[arg(long = "as", value_name = "NEW_ID")]
        new_id: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum RuntimeCmd {
    /// Configured runtimes with their commit, binary hash and capabilities.
    List,
    /// Switch to another runtime, after the active streams end.
    Use {
        id: String,
        /// Cancel the active streams instead of waiting for them.
        #[arg(long)]
        force: bool,
    },
    /// Start a runtime aside, check that it answers a chat, and store a record. The main
    /// runtime stops for that time and is restored.
    Validate {
        id: String,
        /// Cancel the active streams instead of waiting for them.
        #[arg(long)]
        force: bool,
    },
    /// Give a runtime the validated build of another one; the old build is kept as `previous`.
    Promote {
        candidate: String,
        /// The runtime that gets the build.
        #[arg(long = "to")]
        target: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum ServiceCmd {
    Start,
    /// Stop the runtime (destructive: needs --yes).
    Stop {
        #[arg(long)]
        yes: bool,
    },
    Restart,
}

#[derive(Subcommand, Debug)]
pub enum ProcessCmd {
    /// The latest process table (GPU memory merged in).
    List,
    /// SIGTERM, then SIGKILL after the grace period.
    Term { pid: u32 },
    /// SIGKILL (destructive: needs --yes).
    Kill {
        pid: u32,
        #[arg(long)]
        yes: bool,
    },
}
