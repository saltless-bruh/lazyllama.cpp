use clap::Parser;
use saltnitor::cli::{self, Cli};

#[tokio::main]
async fn main() {
    let exit = cli::run(Cli::parse()).await;
    std::process::exit(exit.code());
}
