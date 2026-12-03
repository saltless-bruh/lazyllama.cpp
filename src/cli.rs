//! Command-line flags. They override `config.toml`.
use clap::Parser;

/// Saltnitor: High-performance hybrid hardware monitor and LLM orchestrator.
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
pub struct Cli {
    #[arg(short, long)]
    pub port: Option<u16>, // Changed to Option so we know if the user explicitly typed it

    #[arg(long)]
    pub host: Option<String>,

    #[arg(short, long)]
    pub service_name: Option<String>,

    /// Config file to load (default: $XDG_CONFIG_HOME/saltnitor/config.toml, then ~/.config/...).
    #[arg(long, value_name = "FILE")]
    pub config: Option<std::path::PathBuf>,
}
