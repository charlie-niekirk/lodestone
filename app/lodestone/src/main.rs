//! Lodestone binary: starts the UI by default, or runs a CLI command headless.
//!
//! Every command honours `LODESTONE_DATA_DIR`. Launcher messages go to stderr; `create` prints
//! only the new instance id on stdout and `launch` prints the game's log there.

mod cli;

use clap::{Parser, Subcommand};
use lodestone_core::{Core, CoreConfig};
use std::process::ExitCode;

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
    /// List Minecraft versions from Mojang's manifest (releases only by default).
    Versions {
        /// Include snapshots and old alpha/beta versions.
        #[arg(long)]
        snapshots: bool,
    },
    /// Create a vanilla instance and print its id.
    Create {
        /// Display name; the id is derived from it.
        #[arg(long)]
        name: String,
        /// Minecraft version id exactly as the manifest spells it (`1.21.1`, `26.1`).
        #[arg(long)]
        version: String,
        #[arg(long)]
        group: Option<String>,
    },
    /// Install what an instance needs (if anything) and start it.
    Launch {
        /// Instance id (see `instance.toml` directories under the data dir).
        id: String,
        /// Resolve everything and print the command line (token redacted) without installing
        /// game files or starting the game. Version metadata is still fetched; accounts are
        /// not touched (a placeholder identity is used).
        #[arg(long)]
        dry_run: bool,
        /// Launch with an offline development profile of this name (debug builds only).
        #[arg(long, value_name = "NAME")]
        dev_offline: Option<String>,
        /// Stop the game once it logs a render-ready line and exit 0 (1 on timeout or if the
        /// game exits first). See `lodestone_launch::RENDER_READY_PATTERNS`.
        #[arg(long)]
        quit_after_render: bool,
        /// Stop the game after this many seconds and exit 1. Counted from when the game
        /// starts (after any install); it also bounds waiting for the game to exit.
        #[arg(long, value_name = "SECS")]
        timeout: Option<u64>,
    },
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("LODESTONE_LOG")
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let cli = Cli::parse();
    let command = cli.command.unwrap_or(Command::Ui);
    let core = match Core::start(CoreConfig::default()) {
        Ok(core) => core,
        Err(e) => {
            eprintln!("error: could not start Lodestone: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Command::Ui = command {
        lodestone_ui::run_with_core(core);
        return ExitCode::SUCCESS;
    }

    // Commands run on the core's runtime; this thread just waits for them.
    let task = core.run({
        let core = core.clone();
        async move {
            match command {
                Command::Ui => Ok(ExitCode::SUCCESS),
                Command::Versions { snapshots } => cli::versions(core, snapshots).await,
                Command::Create {
                    name,
                    version,
                    group,
                } => cli::create(core, name, version, group).await,
                Command::Launch {
                    id,
                    dry_run,
                    dev_offline,
                    quit_after_render,
                    timeout,
                } => {
                    cli::launch(
                        core,
                        cli::LaunchArgs {
                            id,
                            dry_run,
                            dev_offline,
                            quit_after_render,
                            timeout: timeout.map(std::time::Duration::from_secs),
                        },
                    )
                    .await
                }
            }
        }
    });
    match futures::executor::block_on(task) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
