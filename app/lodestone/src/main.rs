//! Lodestone binary: starts the UI by default, or runs a CLI command headless.

use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "lodestone",
    version,
    about = "A fast, native Minecraft: Java Edition launcher"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Open the launcher window (default).
    Ui,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("LODESTONE_LOG")
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let cli = Cli::parse();
    match cli.command.unwrap_or(Command::Ui) {
        Command::Ui => lodestone_ui::run(),
    }
    Ok(())
}
