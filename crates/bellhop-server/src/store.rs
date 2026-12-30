//! Every query. The rules for accepting a write are in `bellhop-protocol`.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use bellhop_protocol::accept::{Admission, Quota, Stored, Usage, admit, check, decide};
use bellhop_protocol::ids::{
    AccountId, Bytes, CollectionId, DeviceId, FileId, Generation, PairingId, RecordId, RowHash,
    RowsSum, Token, WriteId,
};
use bellhop_protocol::wire::{
    Answer, Bundle, Call, Changes, DeviceState, FileCall, LastBatch, Limits, NewAccount, ROW,
    Refusal, Row, Version, WriteBatch, WriteResult,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgPool, PgPoolOptions, PgRow};
use sqlx::{PgConnection, Row as _, query, query_scalar};

use crate::config::Config;
use crate::counter::{Counter, Wait};
use crate::devices::{answer_pairing, devices, insert, last_synced, restore_words};
use crate::files::{Files, Seen, lost_files, note_holds};
use crate::purge::Purged;
use crate::removals::{self, Removal};

static MIGRATIONS: sqlx::migrate::Migrator = sqlx::migrate!();

#[derive(Debug, thiserror::Error)]
pub enum Failure {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Wait(#[from] Wait),
    #[error("the database failed: {0}")]
    Database(#[from] sqlx::Error),
    #[error("the database holds a value that this version does not understand")]
    Stored,
    #[error("the store for files failed: {0}")]
    Files(anyhow::Error),
    #[error("purge or restored is still running. Try again when it is done")]
    Busy,
    #[error("the removal log failed: {0}")]
    Log(#[from] io::Error),
}

pub(crate) type Result<T, E = Failure> = std::result::Result<T, E>;

/// Who asks, and what every answer names.
pub(crate) struct Session {
    pub account: AccountId,
    pub device: DeviceId,
    pub generation: Generation,
    pub key_epoch: u32,
    /// Whether the recovery words ask, and not a device.
    pub recovery: bool,
}

pub struct Store {
    pub(crate) pool: PgPool,
    pub(crate) limits: Limits,
    quota: Quota,
    page_rows: usize,
    page_bytes: usize,
    pub(crate) account_devices: usize,
    pub(crate) account_changes_per_day: u32,
    /// The changes of the devices by an account's devices, or by its words.
    pub(crate) changes: Counter<(AccountId, bool)>,
    pub(crate) pairing_seconds: u32,
    pub(crate) removal_log: PathBuf,
    log_clients: bool,
    pub(crate) files: Option<Arc<Files>>,
}

pub(crate) fn id<const N: usize>(row: &PgRow, column: &str) -> Result<[u8; N]> {
    let bytes: &[u8] = row.try_get(column)?;
    bytes.try_into().map_err(|_| Failure::Stored)
}

/// Postgres has no unsigned numbers.
pub(crate) fn unsigned<T: TryFrom<i64>>(row: &PgRow, column: &str) -> Result<T> {
    let number: i64 = row.try_get(column)?;
    number.try_into().map_err(|_| Failure::Stored)
}

pub(crate) fn signed(number: impl TryInto<i64>) -> Result<i64> {
    // A client can send any number. One this high was never given out.
    number.try_into().map_err(|_| Refusal::BadRequest.into())
}

/// Everything that an account changes happens under this lock. `restored` takes
/// the two in the same order.
pub(crate) async fn lock(tx: &mut PgConnection, account: &[u8]) -> Result<Option<PgRow>> {
    let server = query("SELECT FROM server FOR SHARE");
    server.execute(&mut *tx).await?;
    let account =
        query("SELECT records, bytes FROM accounts WHERE id = $1 FOR UPDATE").bind(account);
    Ok(account.fetch_optional(tx).await?)
}

fn json<T: Serialize>(generation: Generation, key_epoch: u32, value: T) -> Result<Vec<u8>> {
    let answer = Answer {
        generation,
        key_epoch,
        value,
    };
    serde_json::to_vec(&answer).map_err(|_| Failure::Stored)
}

fn last_batch(row: &PgRow) -> Result<Option<LastBatch>> {
    let text: Option<&str> = row.try_get("last_batch")?;
    text.map(|text| serde_json::from_str(text).map_err(|_| Failure::Stored))
        .transpose()
}

impl Store {
    pub async fn connect(config: &Config) -> Result<Self> {
        let files = config.files.as_ref().map(Files::new).transpose();
        let pool = PgPoolOptions::new()
            .max_connections(config.database_connections)
            .connect(&config.database_url)
            .await?;
        Ok(Self {
            pool,
            limits: config.limits(),
            quota: config.quota(),
            page_rows: config.page_rows,
            page_bytes: config.page_bytes,
            account_devices: config.account_devices,
            account_changes_per_day: config.account_changes_per_day,
            changes: Counter::new(86_400),
            pairing_seconds: config.pairing_seconds,
            removal_log: config.removal_log.clone(),
            log_clients: config.log_clients,
            files: files.map_err(Failure::Files)?.map(Arc::new),
        })
    }

    pub async fn migrate(&self) -> Result<(), sqlx::migrate::MigrateError> {
        MIGRATIONS.run(&self.pool).await
    }

    /// Fails while a migration of this version is missing in the database.
    pub async fn check_tables(&self) -> anyhow::Result<()> {
        let ours: Vec<i64> = MIGRATIONS.iter().map(|it| it.version).collect();
        let there: Vec<i64> = query_scalar("SELECT version FROM _sqlx_migrations WHERE success")
            .fetch_all(&self.pool)
            .await
            .context("cannot read which migrations have run: run `migrate` first")?;
        anyhow::ensure!(
            ours.iter().all(|version| there.contains(version)),
            "the tables are from before an update: run `migrate` first"
        );
        Ok(())
    }

    /// Makes sure that the log of removals can be written, before a removal
    /// needs it. Only the first start makes one: later, a log that is gone is an
    /// error, also when no account is left.
    pub async fn open_removal_log(&self) -> anyhow::Result<()> {
        let path = self.removal_log.display();
        // A second server waits here, and then knows that there is a log.
        let mut tx = self.pool.begin().await?;
        let made = query_scalar("SELECT has_removal_log FROM server FOR UPDATE");
        let made: bool = made.fetch_one(&mut *tx).await?;
        let log = (OpenOptions::new().create(!made).append(true)).open(&self.removal_log);
        if made && matches!(&log, Err(error) if error.kind() == io::ErrorKind::NotFound) {
            anyhow::bail!(
                "{path} is gone. Put it back, or make an empty file if you will never restore \
                 a backup from before today"
            );
        }
        log.with_context(|| format!("cannot write {path}"))?;
        let made = query("UPDATE server SET has_removal_log = true");
        made.execute(&mut *tx).await?;
        tx.commit().await?;
        // A crash can have left some.
        Ok(self.log_removals().await?)
    }

    /// Notes a removal in the transaction that makes it. So the log never names
    /// one that did not happen.
    pub(crate) async fn note(&self, tx: &mut PgConnection, removal: &Removal) -> Result<()> {
        // While the removal can still be refused.
        removals::append(&self.removal_log, "")?;
        let note = query("INSERT INTO removals VALUES ($1)").bind(removal.line()?);
        note.execute(tx).await?;
        Ok(())
    }

    /// Moves what is noted to the log. After a crash in between a line can be
    /// there twice, and `restored` does the same for it as for one.
    pub(crate) async fn log_removals(&self) -> Result<()> {
        let waiting = query_scalar("SELECT EXISTS (SELECT FROM removals)");
        if waiting.fetch_one(&self.pool).await? {
            let mut tx = self.pool.begin().await?;
            self.move_lines(&mut tx).await?;
            tx.commit().await?;
        }
        Ok(())
    }

    async fn move_lines(&self, tx: &mut PgConnection) -> Result<()> {
        let lines: Vec<String> = query_scalar("DELETE FROM removals RETURNING lines")
            .fetch_all(tx)
            .await?;
        Ok(removals::append(&self.removal_log, &lines.concat())?)
    }

    /// Finishes a restore that nobody has finished: the disk with the removal log
    /// knows more than the database. Then both get the next mark, so that a backup
    /// from before this moment is noticed later.
    pub async fn notice_restore(&self) -> anyhow::Result<bool> {
        // The files first. The database is never behind what they had by then.
        let mark = removals::mark(&self.removal_log)?;
        let (mut accounts, mut epochs) = (Vec::new(), Vec::new());
        for removal in removals::read(&self.removal_log)? {
            let (account, key_epoch) = match removal {
                Removal::Account(account) => (account, i64::MAX),
                Removal::Epoch {
                    account, key_epoch, ..
                } => (account, i64::from(key_epoch)),
                Removal::Asked { .. } => continue,
            };
            accounts.push(account.0.to_vec());
            epochs.push(key_epoch);
        }
        let behind = query_scalar(
            "SELECT number < $1 OR EXISTS (
                 SELECT FROM unnest($2::bytea[], $3::bigint[]) AS log (id, key_epoch)
                 JOIN accounts a ON a.id = log.id WHERE a.key_epoch < log.key_epoch)
             FROM mark",
        );
        let behind = behind.bind(mark).bind(accounts).bind(epochs);
        let behind = behind.fetch_one(&self.pool).await?;
        if behind {
            tracing::warn!("the database is older than the removal log: finishing its restore");
            self.restored(false).await?;
        }
        let next = "UPDATE mark SET number = number + 1 RETURNING number";
        let next = query_scalar(next).fetch_one(&self.pool).await?;
        removals::set_mark(&self.removal_log, next)?;
        Ok(behind)
    }

    /// Makes an invite, which creates one account.
    pub async fn invite(&self, days: u32) -> Result<String> {
        let code = PairingId::random().to_text();
        query(
            "INSERT INTO invites (code_hash, expires_at)
             VALUES ($1, now() + make_interval(days => $2::int))",
        )
        .bind(Sha256::digest(&code).to_vec())
        .bind(signed(days)?)
        .execute(&self.pool)
        .await?;
        Ok(code)
    }

    /// Deletes what has expired.
    pub async fn purge(&self) -> anyhow::Result<Purged> {
        let pairings = query("DELETE FROM pairings WHERE expires_at <= now()")
            .execute(&self.pool)
            .await?;
        let invites = query("DELETE FROM invites WHERE expires_at <= now()")
            .execute(&self.pool)
            .await?;
        // Before the files, because their store can be out of reach. The first
        // `serve` makes the log, and can come later.
        if self.removal_log.exists() {
            // Else it could delete a file that a device still has to name again.
            self.notice_restore().await?;
            removals::compact(&self.removal_log)?;
        }
        let mut purged = self.purge_files().await?;
        purged.rows = pairings.rows_affected() + invites.rows_affected();
        Ok(purged)
    }

    /// Deletes an account for the operator, and returns how many records and
    /// bytes it had, or nothing when there is no such account.
    pub async fn delete_account(&self, account: AccountId) -> Result<Option<(u64, u64)>> {
        let mut tx = self.pool.begin().await?;
        let had = match lock(&mut tx, &account.0).await? {
            Some(row) => Some((unsigned(&row, "records")?, unsigned(&row, "bytes")?)),
            None => None,
        };
        if had.is_some() {
            self.delete(&mut tx, account).await?;
        }
        tx.commit().await?;
        // As in `answer`: also when an earlier try stopped before this.
        self.log_removals().await?;
        Ok(had)
    }

    async fn delete(&self, tx: &mut PgConnection, account: AccountId) -> Result<()> {
        self.note(tx, &Removal::Account(account)).await?;
        let delete = query("DELETE FROM accounts WHERE id = $1");
        delete.bind(&account.0[..]).execute(tx).await?;
        Ok(())
    }

    async fn is_deleted(&self, tx: &mut PgConnection, account: AccountId) -> Result<bool> {
        // First the lines that wait, because they can go into the file meanwhile.
        let waiting: Vec<String> = query_scalar("SELECT lines FROM removals")
            .fetch_all(tx)
            .await?;
        let removal = Removal::Account(account);
        let line = serde_json::to_string(&removal).map_err(io::Error::from)?;
        Ok(waiting.concat().lines().any(|waits| waits == line)
            || removals::read(&self.removal_log)?.contains(&removal))
    }

    /// Finishes a restore from a backup: applies the removals that the backup
    /// does not know, and starts a new generation. Without the log only recovery
    /// words can sign in, and every device pairs again.
    pub async fn restored(&self, log_is_lost: bool) -> anyhow::Result<Generation> {
        let alone = self.alone().await?;
        let mut tx = self.pool.begin().await?;
        let generation = Generation::random();
        query("UPDATE server SET generation = $1, restored_at = now()")
            .bind(&generation.0[..])
            .execute(&mut *tx)
            .await?;
        let mut removals = Vec::new();
        if !log_is_lost {
            let path = self.removal_log.display();
            let what =
                || format!("cannot use {path}, which names the devices that must stay removed");
            // The backup can have lines that wait, and they can be the newest. Only
            // now, because the server can run. From here on it removes nothing.
            self.move_lines(&mut tx).await.with_context(what)?;
            removals = removals::read(&self.removal_log).with_context(what)?;
        }
        // Also without the log, or the next start would do all this again.
        let mark = "UPDATE mark SET number = greatest(number, $1)";
        let mark = query(mark).bind(removals::mark(&self.removal_log)?);
        mark.execute(&mut *tx).await?;
        // `purge` can have deleted these since the backup. Then the database would
        // say that they are whole. A device names one like a file that the backup
        // lacks, and the server looks into the store. One that is marked stays until
        // the next `purge`, see `USELESS`. So does one that has lost a part.
        let free = "DELETE FROM files
             WHERE deleting_since IS NULL AND (free_since IS NOT NULL OR finished_at IS NULL
                 AND NOT EXISTS (SELECT FROM records WHERE account_id = files.account_id AND file_id = files.id))";
        query(free).execute(&mut *tx).await?;
        for removal in &removals {
            let (account, key_epoch, gone) = match removal {
                Removal::Account(account) => {
                    let delete = query("DELETE FROM accounts WHERE id = $1");
                    delete.bind(&account.0[..]).execute(&mut *tx).await?;
                    continue;
                }
                // Nobody has the new key yet, and the old words still count. The
                // next change cannot name a device that is gone from here, and
                // would end this entry. So it gets one that stays.
                Removal::Asked { account, gone, .. } => {
                    let stays = Removal::Epoch {
                        account: *account,
                        key_epoch: 0,
                        gone: gone.clone(),
                        words: Vec::new(),
                    };
                    self.note(&mut tx, &stays).await?;
                    (account, &0, gone)
                }
                Removal::Epoch {
                    account,
                    key_epoch,
                    gone,
                    ..
                } => (account, key_epoch, gone),
            };
            // Older words go too, in case the log missed the line that names them.
            query(
                "DELETE FROM devices WHERE account_id = $1
                 AND (token_hash = ANY($2) OR recovery AND bundle_epoch < $3)",
            )
            .bind(&account.0[..])
            .bind(
                gone.iter()
                    .map(|token| token.0.to_vec())
                    .collect::<Vec<_>>(),
            )
            .bind(i64::from(*key_epoch))
            .execute(&mut *tx)
            .await?;
        }
        // Only now, because another account can have had the same words before.
        for removal in &removals {
            if let Removal::Epoch {
                account,
                key_epoch,
                words,
                ..
            } = removal
            {
                query("UPDATE accounts SET key_epoch = greatest(key_epoch, $2) WHERE id = $1")
                    .bind(&account.0[..])
                    .bind(i64::from(*key_epoch))
                    .execute(&mut *tx)
                    .await?;
                for words in words {
                    restore_words(&mut tx, *account, words, *key_epoch).await?;
                }
            }
        }
        query("DELETE FROM devices WHERE $1 AND NOT recovery")
            .bind(log_is_lost)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Self::let_go(alone).await;
        Ok(generation)
    }

    pub async fn generation(&self) -> Result<Generation> {
        let row = query("SELECT generation FROM server")
            .fetch_one(&self.pool)
            .await?;
        Ok(Generation(id(&row, "generation")?))
    }

    /// Whose token it is. A device signs in only after it has saved its keys, so the
    /// messages of its pairing can go.
    pub async fn account(&self, token: &Token) -> Result<Option<AccountId>> {
        let row = query(
            "SELECT account_id, id, EXISTS (SELECT FROM pairings
                 WHERE account_id = devices.account_id AND device_id = devices.id) AS waits
             FROM devices WHERE token_hash = $1",
        );
        let row = row.bind(&token.hash().0[..]).fetch_optional(&self.pool);
        let Some(row) = row.await? else {
            return Ok(None);
        };
        let account = AccountId(id(&row, "account_id")?);
        if row.try_get("waits")? {
            let gone = query("DELETE FROM pairings WHERE account_id = $1 AND device_id = $2")
                .bind(&account.0[..])
                .bind(row.try_get::<Vec<u8>, _>("id")?);
            if let Err(error) = gone.execute(&self.pool).await {
                // The next request tries it again.
                tracing::warn!("the messages of a pairing are still there: {error}");
            }
        }
        Ok(Some(account))
    }

    /// The answer, and how many records came or went, for the log.
    pub async fn answer(
        &self,
        token: Option<&Token>,
        call: Call,
    ) -> Result<(Vec<u8>, Option<usize>)> {
        let answer = self.decide(token, call).await;
        // Nobody hears that something is gone before the log has it, also not
        // from a second try after an answer that got lost.
        self.log_removals().await?;
        answer
    }

    /// An account's name in the server's own log: enough to tell two apart, and
    /// to find the whole id in the database. It is there only on request,
    /// because with the times it says when somebody uses the app.
    #[must_use]
    pub fn log_name(&self, account: Option<AccountId>) -> Option<String> {
        let account = account.filter(|_| self.log_clients)?;
        Some(account.to_text().chars().take(8).collect())
    }

    async fn decide(&self, token: Option<&Token>, call: Call) -> Result<(Vec<u8>, Option<usize>)> {
        call.check_message(self.limits.record_bytes)?;
        if let Call::File(call) = &call {
            // First, so that a server without files answers as to any call that
            // it does not know.
            self.files()?;
            call.check()?;
        }
        let answer = match call {
            Call::CreateAccount(new) => {
                self.create(&new).await?;
                json(self.generation().await?, 0, ())
            }
            Call::ReadPairing(pairing) => json(
                self.generation().await?,
                0,
                self.read_pairing(pairing).await?,
            ),
            Call::JoinPairing(pairing, message) => {
                self.join_pairing(pairing, &message).await?;
                json(self.generation().await?, 0, ())
            }
            call => {
                let token = token.ok_or(Refusal::Unauthorized)?;
                let parts = match &call {
                    Call::File(call) => self.parts(token, call).await?,
                    _ => Seen::default(),
                };
                return self.answer_device(token, call, &parts).await;
            }
        };
        Ok((answer?, None))
    }

    async fn answer_device(
        &self,
        token: &Token,
        call: Call,
        parts: &Seen,
    ) -> Result<(Vec<u8>, Option<usize>)> {
        if let Call::Changes { .. } = call {
            // Only a sync sends this one. It writes once a day.
            query(
                "UPDATE devices SET last_synced = (now() AT TIME ZONE 'UTC')::date
                 WHERE token_hash = $1 AND NOT recovery
                   AND last_synced IS DISTINCT FROM (now() AT TIME ZONE 'UTC')::date",
            )
            .bind(&token.hash().0[..])
            .execute(&self.pool)
            .await?;
        }
        let mut tx = self.pool.begin().await?;
        let reads = matches!(
            call,
            Call::DeviceState
                | Call::Devices
                | Call::Changes { .. }
                | Call::File(FileCall::Download { .. } | FileCall::IsWhole { .. })
        );
        if reads {
            query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
                .execute(&mut *tx)
                .await?;
        }
        let account =
            query_scalar::<_, Vec<u8>>("SELECT account_id FROM devices WHERE token_hash = $1")
                .bind(&token.hash().0[..])
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(Refusal::Unauthorized)?;
        if !reads {
            lock(&mut tx, &account).await?;
        }
        // Read under the lock, because the device may be gone by now.
        let row = query(
            "SELECT s.generation, a.id AS account, a.key_epoch, a.counter, a.records, a.bytes, a.rows_sum,
                    d.id AS device, d.recovery, d.last_batch, d.bundle, d.bundle_epoch
             FROM devices d JOIN accounts a ON a.id = d.account_id CROSS JOIN server s
             WHERE d.token_hash = $1",
        )
        .bind(&token.hash().0[..])
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Refusal::Unauthorized)?;
        let session = Session {
            account: AccountId(id(&row, "account")?),
            device: DeviceId(id(&row, "device")?),
            generation: Generation(id(&row, "generation")?),
            key_epoch: unsigned(&row, "key_epoch")?,
            recovery: row.try_get("recovery")?,
        };
        let Session {
            generation,
            mut key_epoch,
            ..
        } = session;
        let (mut records, mut events) = (None, Vec::new());
        let answer = match call {
            Call::DeviceState => json(
                generation,
                key_epoch,
                DeviceState {
                    device: session.device,
                    last_batch: last_batch(&row)?,
                    limits: self.limits,
                    bundle: Bundle {
                        key_epoch: unsigned(&row, "bundle_epoch")?,
                        sealed: Bytes(row.try_get("bundle")?),
                    },
                    last_synced: last_synced(&mut tx, session.account).await?,
                    lost_files: lost_files(&mut tx, session.account).await?,
                },
            ),
            Call::Changes { after, bytes } => {
                let sum = RowsSum(id(&row, "rows_sum")?);
                let changes = self.changes(&mut tx, &session, after, bytes, sum).await?;
                records = Some(changes.rows.len());
                json(generation, key_epoch, changes)
            }
            Call::Write(batch) => {
                let account = Usage {
                    counter: unsigned(&row, "counter")?,
                    key_epoch,
                    records: unsigned(&row, "records")?,
                    bytes: unsigned(&row, "bytes")?,
                    rows: RowsSum(id(&row, "rows_sum")?),
                };
                let last = last_batch(&row)?;
                records = Some(batch.writes.len());
                let results = self
                    .write(&mut tx, &session, account, last.as_ref(), &batch)
                    .await?;
                json(generation, key_epoch, results)
            }
            Call::Devices => json(generation, key_epoch, devices(&mut tx, &session).await?),
            Call::RaiseEpoch(raise) => {
                events = self.raise(&mut tx, &session, &raise).await?;
                key_epoch = raise.to;
                json(generation, key_epoch, ())
            }
            Call::DeleteAccount => {
                self.delete(&mut tx, session.account).await?;
                events.push("an account was deleted");
                json(generation, key_epoch, ())
            }
            Call::OpenPairing => {
                let pairing = self.open_pairing(&mut tx, &session).await?;
                json(generation, key_epoch, pairing)
            }
            Call::AnswerPairing(pairing, message) => {
                answer_pairing(&mut tx, &session, pairing, &message).await?;
                json(generation, key_epoch, ())
            }
            Call::FinishPairing(pairing, finish) => {
                events = self
                    .finish_pairing(&mut tx, &session, pairing, &finish)
                    .await?;
                key_epoch = finish.raise.to;
                json(generation, key_epoch, ())
            }
            Call::File(FileCall::Reserve { file, size }) => {
                let new = (file, size);
                let missing = self.reserve(&mut tx, &session, new, parts).await?;
                json(generation, key_epoch, missing)
            }
            Call::File(FileCall::IsWhole { file, size }) => {
                let asked = (file, size);
                let is_whole = self.is_whole(&mut tx, &session, asked, parts).await?;
                json(generation, key_epoch, is_whole)
            }
            Call::File(FileCall::Finish { file }) => {
                self.finish(&mut tx, &session, file, parts).await?;
                json(generation, key_epoch, ())
            }
            Call::File(call) => {
                let links = self.links(&mut tx, &session, &call).await?;
                json(generation, key_epoch, links)
            }
            Call::CreateAccount(_) | Call::ReadPairing(_) | Call::JoinPairing(..) => {
                Err(Refusal::BadRequest.into())
            }
        }?;
        tx.commit().await?;
        // Only now it is true.
        for event in events {
            tracing::info!(account = self.log_name(Some(session.account)), "{event}");
        }
        Ok((answer, records))
    }

    async fn changes(
        &self,
        tx: &mut PgConnection,
        session: &Session,
        after: u64,
        bytes: u64,
        sum: RowsSum,
    ) -> Result<Changes> {
        // Adds up the sizes first, so that Postgres reads only the ciphertexts
        // of this page. A page always has a row, or a large one would block. One
        // that is larger than the device takes comes as its hash. Postgres reads
        // it for that, so it counts whole for `page_bytes`.
        let found = query(
            "WITH next AS (
                 SELECT seq, octet_length(ciphertext) + $6::bigint AS size
                 FROM records WHERE account_id = $1 AND seq > $2 ORDER BY seq LIMIT $3 + 1
             ), page AS (
                 SELECT seq, size > $5 AS is_left_out, row_number() OVER up AS number,
                        sum(size) OVER up AS reads,
                        sum(CASE WHEN size > $5 THEN $6 ELSE size END) OVER up AS sends
                 FROM next WINDOW up AS (ORDER BY seq)
             )
             SELECT collection_id, record_id, seq, write_id, key_epoch, deleted, generation, file_id,
                    CASE WHEN is_left_out THEN ''::bytea ELSE ciphertext END AS ciphertext,
                    CASE WHEN is_left_out THEN
                        sha256(substring(int8send(key_epoch) FROM 5) || ciphertext) END AS left_out,
                    (SELECT count(*) FROM next) AS found
             FROM records JOIN page USING (seq)
             WHERE account_id = $1 AND number <= $3
               AND (number = 1 OR (reads <= $4 AND sends <= $5))
             ORDER BY seq",
        )
        .bind(&session.account.0[..])
        .bind(signed(after)?)
        .bind(signed(self.page_rows)?)
        .bind(signed(self.page_bytes)?)
        .bind(i64::try_from(bytes).unwrap_or(i64::MAX))
        .bind(signed(ROW)?)
        .fetch_all(tx)
        .await?;
        let more = match found.first() {
            Some(row) => unsigned::<usize>(row, "found")? > found.len(),
            None => false,
        };
        let rows = found.iter().map(|row| {
            Ok(Row {
                collection: CollectionId(id(row, "collection_id")?),
                record: RecordId(id(row, "record_id")?),
                seq: unsigned(row, "seq")?,
                write_id: WriteId(id(row, "write_id")?),
                key_epoch: unsigned(row, "key_epoch")?,
                deleted: row.try_get("deleted")?,
                file_id: (row.try_get::<Option<&[u8]>, _>("file_id")?)
                    .map(|file| FileId::from_slice(file).ok_or(Failure::Stored))
                    .transpose()?,
                ciphertext: Bytes(row.try_get("ciphertext")?),
                left_out: (row.try_get::<Option<&[u8]>, _>("left_out")?)
                    .map(|hash| RowHash::from_slice(hash).ok_or(Failure::Stored))
                    .transpose()?,
                generation: Generation(id(row, "generation")?),
            })
        });
        let rows: Vec<Row> = rows.collect::<Result<_>>()?;
        Ok(Changes {
            next: rows.last().map_or(after, |row| row.seq),
            rows,
            more,
            sum,
        })
    }

    async fn write(
        &self,
        tx: &mut PgConnection,
        session: &Session,
        mut account: Usage,
        last: Option<&LastBatch>,
        batch: &WriteBatch,
    ) -> Result<Vec<WriteResult>> {
        check(batch, &self.limits)?;
        let digest = batch.digest();
        if let Admission::Repeated(results) = admit(last, batch, &digest)? {
            return Ok(results);
        }
        if batch.generation != session.generation {
            return Err(Refusal::GenerationChanged.into());
        }
        let ids = |pick: fn(&bellhop_protocol::wire::Write) -> &[u8]| -> Vec<Vec<u8>> {
            batch.writes.iter().map(|w| pick(w).to_vec()).collect()
        };
        let found = query(
            "SELECT collection_id, record_id, seq, write_id, length(ciphertext)::bigint AS bytes,
                    file_id
             FROM records JOIN unnest($2::bytea[], $3::bytea[]) AS w (collection_id, record_id)
                  USING (collection_id, record_id)
             WHERE account_id = $1",
        )
        .bind(&session.account.0[..])
        .bind(ids(|write| &write.collection.0))
        .bind(ids(|write| &write.record.0))
        .fetch_all(&mut *tx)
        .await?;
        let named = batch.writes.iter().filter_map(|write| write.file_id);
        let mut files: Vec<Vec<u8>> = named.map(|file| file.0.to_vec()).collect();
        let finished = self.finished(&mut *tx, session, &files).await?;
        let mut stored = HashMap::new();
        for row in &found {
            files.extend(row.try_get::<Option<Vec<u8>>, _>("file_id")?);
            let key = (
                CollectionId(id(row, "collection_id")?),
                RecordId(id(row, "record_id")?),
            );
            let version = Version {
                seq: unsigned(row, "seq")?,
                write_id: WriteId(id(row, "write_id")?),
            };
            let bytes = unsigned(row, "bytes")?;
            stored.insert(key, Stored { version, bytes });
        }

        let results = decide(&mut account, &self.quota, &stored, &finished, &batch.writes);
        for (write, result) in batch.writes.iter().zip(&results) {
            let WriteResult::Accepted { seq } = *result else {
                continue;
            };
            query(
                "INSERT INTO records (account_id, collection_id, record_id, seq, write_id,
                                      key_epoch, deleted, ciphertext, generation, file_id)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
                 ON CONFLICT (account_id, collection_id, record_id) DO UPDATE
                 SET seq = excluded.seq, write_id = excluded.write_id,
                     key_epoch = excluded.key_epoch, deleted = excluded.deleted,
                     ciphertext = excluded.ciphertext, generation = excluded.generation,
                     file_id = excluded.file_id, written_at = now()",
            )
            .bind(&session.account.0[..])
            .bind(&write.collection.0[..])
            .bind(&write.record.0[..])
            .bind(signed(seq)?)
            .bind(&write.write_id.0[..])
            .bind(i64::from(write.key_epoch))
            .bind(write.deleted)
            .bind(&write.ciphertext.0)
            .bind(&session.generation.0[..])
            .bind(write.file_id.map(|file| file.0.to_vec()))
            .execute(&mut *tx)
            .await?;
        }
        note_holds(&mut *tx, session.account, &files).await?;
        query(
            "UPDATE accounts SET counter = $2, records = $3, bytes = $4, rows_sum = $5
             WHERE id = $1",
        )
        .bind(&session.account.0[..])
        .bind(signed(account.counter)?)
        .bind(signed(account.records)?)
        .bind(signed(account.bytes)?)
        .bind(&account.rows.0[..])
        .execute(&mut *tx)
        .await?;
        let last = LastBatch {
            id: batch.id,
            digest,
            results,
        };
        query("UPDATE devices SET last_batch = $3 WHERE account_id = $1 AND id = $2")
            .bind(&session.account.0[..])
            .bind(&session.device.0[..])
            .bind(serde_json::to_string(&last).map_err(|_| Failure::Stored)?)
            .execute(&mut *tx)
            .await?;
        Ok(last.results)
    }

    async fn create(&self, new: &NewAccount) -> Result<()> {
        let first = new.devices.first().ok_or(Refusal::BadRequest)?;
        let mut tx = self.pool.begin().await?;
        let made = query("INSERT INTO accounts (id) VALUES ($1) ON CONFLICT DO NOTHING")
            .bind(&new.account.0[..])
            .execute(&mut *tx)
            .await?;
        if made.rows_affected() == 0 {
            // The same request again, whose answer was lost.
            let known: bool = query_scalar(
                "SELECT EXISTS (SELECT FROM devices WHERE account_id = $1 AND token_hash = $2)",
            )
            .bind(&new.account.0[..])
            .bind(&first.token.0[..])
            .fetch_one(&mut *tx)
            .await?;
            return if known {
                Ok(())
            } else {
                Err(Refusal::BadInvite.into())
            };
        }
        let used = query("DELETE FROM invites WHERE code_hash = $1 AND expires_at > now()")
            .bind(Sha256::digest(&new.invite).to_vec())
            .execute(&mut *tx)
            .await?;
        // The next restore would delete a new account with the id of a deleted
        // one, and it would find the old files in the store.
        if used.rows_affected() == 0 || self.is_deleted(&mut tx, new.account).await? {
            return Err(Refusal::BadInvite.into());
        }
        let sizes = new.devices.iter().map(|device| device.bundle.0.len());
        if sizes.max().unwrap_or(0) > self.limits.record_bytes {
            return Err(Refusal::TooLarge.into());
        }
        if new.devices.len() > self.account_devices {
            return Err(Refusal::TooManyDevices.into());
        }
        for device in &new.devices {
            let added = insert(&mut tx, new.account, device, 1).await;
            // It has waited for an account that is made at the same time.
            if let (Err(Failure::Refused(_)), true) = (&added, device.recovery) {
                let others = "SELECT EXISTS (SELECT FROM devices WHERE token_hash = $1 AND account_id <> $2)";
                let others = query_scalar(others)
                    .bind(&device.token.0[..])
                    .bind(&new.account.0[..]);
                if others.fetch_one(&mut *tx).await? {
                    return Err(Refusal::WordsInUse.into());
                }
            }
            added?;
        }
        tx.commit().await?;
        let account = self.log_name(Some(new.account));
        tracing::info!(account, "an account was made");
        Ok(())
    }
}
