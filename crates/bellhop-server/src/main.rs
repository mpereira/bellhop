//! The command line of the server.

use std::io::IsTerminal;
use std::path::PathBuf;

use anyhow::Context;
use bellhop_server::config::Config;
use bellhop_server::store::Store;
use bellhop_server::{http, removals};
use clap::{Parser, Subcommand};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

#[derive(Parser)]
#[command(about = "The sync server of Bellhop", version)]
struct Arguments {
    /// The config file, in TOML.
    #[arg(long)]
    config: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Answers requests until it is stopped.
    Serve,
    /// Brings the database to this version's tables.
    Migrate,
    /// Prints a code that creates one account.
    Invite,
    /// Deletes expired pairings and invites. Run it every day.
    Purge,
    /// Finishes a restore of the database. Run it before `serve`.
    ///
    /// It keeps removed devices out with the help of the removal log.
    Restored {
        /// The log is lost too. Every device must pair again, after somebody
        /// signs in with the recovery words.
        #[arg(long)]
        removal_log_lost: bool,
    },
    /// Checks the config file and does nothing else.
    ValidateConfig,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_target(false)
        .with_ansi(std::io::stdout().is_terminal())
        .init();
    let arguments = Arguments::parse();
    let config = Config::read(&arguments.config)?;
    if matches!(arguments.command, Command::ValidateConfig) {
        println!("the config is valid");
        return Ok(());
    }
    let store = Store::connect(&config)
        .await
        .context("cannot connect to the database")?;
    match arguments.command {
        Command::Serve => {
            store.generation().await.context("run `migrate` first")?;
            store.open_removal_log().await?;
            let listener = TcpListener::bind(config.listen).await?;
            tracing::info!("listening on {}", listener.local_addr()?);
            axum::serve(listener, http::router(store, &config))
                .with_graceful_shutdown(stopped()?)
                .await?;
        }
        Command::Migrate => store.migrate().await?,
        Command::Invite => println!("{}", store.invite(config.invite_days).await?),
        Command::Purge => println!("deleted {} rows", store.purge().await?),
        Command::Restored { removal_log_lost } => {
            let removals = if removal_log_lost {
                None
            } else {
                let path = &config.removal_log;
                Some(removals::read(path).with_context(|| {
                    format!(
                        "cannot read {}, which names the devices that must stay removed",
                        path.display()
                    )
                })?)
            };
            store.restored(removals.as_deref()).await?;
            println!("the database has a new generation");
        }
        Command::ValidateConfig => {}
    }
    Ok(())
}

fn stopped() -> anyhow::Result<impl Future<Output = ()>> {
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    })
}
