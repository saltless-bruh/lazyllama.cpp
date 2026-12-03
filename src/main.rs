use clap::Parser;
use saltnitor::{cli::Cli, startup};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    startup::run(cli).await
}
