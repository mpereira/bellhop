//! The command line of the server.

use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use bellhop_protocol::ids::AccountId;
use bellhop_server::config::Config;
use bellhop_server::http;
use bellhop_server::store::Store;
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
    /// Prints an invite, which creates one account.
    Invite,
    /// Deletes expired pairings and invites, and files that no record needs. Run
    /// it every day.
    Purge,
    /// Deletes an account for good, as one of its own devices can.
    DeleteAccount {
        /// The account's id, as the removal log has it.
        #[arg(allow_hyphen_values = true)]
        account: String,
    },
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
    if !matches!(arguments.command, Command::Migrate) {
        store.check_tables().await?;
    }
    match arguments.command {
        Command::Serve => {
            store.open_removal_log().await?;
            store.notice_restore().await?;
            let store = Arc::new(store);
            let listener = TcpListener::bind(config.listen).await?;
            tracing::info!(
                protocol = bellhop_protocol::PROTOCOL,
                files = config.files.is_some(),
                client_address = config.client_address,
                log_clients = config.log_clients,
                "bellhop-server {}",
                env!("CARGO_PKG_VERSION")
            );
            tracing::info!("listening on {}", listener.local_addr()?);
            let serve = axum::serve(listener, http::router(store.clone(), &config)?)
                .with_graceful_shutdown(stopped()?);
            tokio::select! {
                served = serve.into_future() => served?,
                () = notice_restores(&store) => {}
            }
            // So that a restore is noticed too when its backup is from the last hour.
            store.notice_restore().await?;
        }
        Command::Migrate => store.migrate().await?,
        Command::Invite => println!("{}", store.invite(config.invite_days).await?),
        Command::Purge => {
            let purged = store.purge().await?;
            println!("deleted {} rows and {} files", purged.rows, purged.files);
            for account in purged.above_limit {
                println!("above account_stored_bytes: {}", account.to_text());
            }
        }
        Command::DeleteAccount { account } => {
            let id = AccountId::from_text(&account).context("this is not an account's id")?;
            let deleted = store.delete_account(id).await.with_context(|| {
                let log = config.removal_log.display();
                format!("cannot delete the account, or cannot write that to {log}")
            })?;
            let (records, bytes) = deleted.context("there is no account with this id")?;
            println!("deleted {account} and its devices: {records} records, {bytes} bytes");
        }
        Command::Restored { removal_log_lost } => {
            store.restored(removal_log_lost).await?;
            println!("the database has a new generation");
        }
        Command::ValidateConfig => {}
    }
    Ok(())
}

/// The database can also be replaced while the server runs.
async fn notice_restores(store: &Store) {
    loop {
        tokio::time::sleep(Duration::from_secs(60 * 60)).await;
        if let Err(error) = store.notice_restore().await {
            tracing::error!("cannot tell whether the database was restored: {error:#}");
        }
    }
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
