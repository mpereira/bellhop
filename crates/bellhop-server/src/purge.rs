//! Deletes files that nothing needs any more, once a day.
//!
//! A file is marked first, while its account is locked. From then on no record
//! can name it. Then its parts go, and at last its row. So a run can stop
//! anywhere, and the next one goes on.

use std::collections::{HashMap, HashSet};

use bellhop_protocol::file::Padded;
use bellhop_protocol::ids::{AccountId, FileId};
use sqlx::{Connection as _, PgConnection, query, query_scalar};

use crate::files::{Parts, note_holds};
use crate::removals::{self, Removal};
use crate::store::{Failure, Result, Store, id, lock, signed, unsigned};

/// Whether a file has no use any more. `$1` is `upload_days`, and `$2` is
/// `file_keep_days`. A day after its last link ended, no part can arrive.
/// A `purge` that has lost its database can still delete parts of one file. So
/// nobody else touches that file for an hour. A mark from before a restore never
/// counts, because the store can have a newer upload of that file.
const USELESS: &str = "CASE WHEN deleting_since IS NOT NULL
         THEN deleting_since < now() - interval '1 hour'
             AND deleting_since > (SELECT coalesce(restored_at, '-infinity') FROM server)
         WHEN links_until > now() - interval '1 day' THEN false
         WHEN finished_at IS NULL AND free_since IS NULL THEN created_at < now() - make_interval(days => $1::int)
         ELSE free_since < now() - make_interval(days => $2::int) END";

/// What the store has of one file.
#[derive(Default)]
struct Found {
    parts: Parts,
    /// When the last part arrived.
    newest: String,
}

/// What a run of `purge` did.
#[derive(Debug, Default)]
pub struct Purged {
    pub rows: u64,
    pub files: u64,
    /// Accounts that have more in the store than `account_stored_bytes`. That can
    /// be after a restore, or when somebody made the limit smaller. Else the store
    /// does not check what a link is for.
    pub above_limit: Vec<AccountId>,
}

impl Store {
    pub(crate) async fn purge_files(&self) -> Result<Purged> {
        let Ok(files) = self.files() else {
            return Ok(Purged::default());
        };
        let mut alone = self.alone().await?;
        let upload_days = signed(files.config.upload_days)?;
        let keep_days = signed(files.config.file_keep_days)?;
        // After a restore, each device gets this long to name its files again.
        let waits = "SELECT coalesce(restored_at > now() - make_interval(days => $1::int), false)
             FROM server";
        let waits = query_scalar(waits).bind(keep_days);
        let waits: bool = waits.fetch_one(&mut alone).await?;
        forget_marks_from_before_a_restore(&mut alone).await?;
        let found = self.found().await?;
        let mut sizes: HashMap<_, u64> = HashMap::new();
        for ((account, _), file) in &found {
            // Without the 16 bytes that each part has on top.
            let size = file.parts.values().map(|size| size.saturating_sub(16));
            *sizes.entry(*account).or_default() += size.sum::<u64>();
        }
        sizes.retain(|_, size| *size > files.config.account_stored_bytes);
        let mut purged = Purged {
            rows: 0,
            files: self
                .purge_unknown(&mut alone, &found, waits, keep_days)
                .await?,
            above_limit: sizes.into_keys().collect(),
        };
        let rows = format!("SELECT account_id, id, size FROM files WHERE {USELESS}");
        let rows = query(sqlx::AssertSqlSafe(rows))
            .bind(upload_days)
            .bind(keep_days);
        for row in rows.fetch_all(&mut alone).await? {
            let (account, file) = (AccountId(id(&row, "account_id")?), FileId(id(&row, "id")?));
            let size = Padded::of(unsigned(&row, "size")?);
            let parts = found.get(&(account, file)).map(|found| &found.parts);
            let links = parts.map(|parts| files.deletions(account, file, parts));
            let mut tx = alone.begin().await?;
            lock(&mut tx, &account.0).await?;
            // The device never said that it was done. The file gets its days now,
            // because a device can still name it.
            let whole = if parts.is_some_and(|parts| size.missing(parts).is_empty()) {
                let finish = "UPDATE files SET finished_at = now(), free_since = now()
                     WHERE account_id = $1 AND id = $2 AND finished_at IS NULL AND deleting_since IS NULL";
                let finish = query(finish).bind(&account.0[..]).bind(&file.0[..]);
                let finished = finish.execute(&mut *tx).await?.rows_affected() > 0;
                note_holds(&mut tx, account, &[file.0.to_vec()]).await?;
                finished
            } else {
                false
            };
            // Once more, because a record can have named it since. This trusts the
            // database's list. After a restore the list is older than the store. A
            // file that was free in the backup, and that a record named since, looks
            // as if nobody wants it. `restored` prevents that, because it forgets
            // such files. The server can miss that it has to run: see G9 in
            // THREAT_MODEL.md.
            let mark = format!(
                "UPDATE files SET deleting_since = now()
                 WHERE account_id = $3 AND id = $4 AND {USELESS}
                 AND NOT EXISTS (SELECT FROM records WHERE account_id = $3 AND file_id = $4)"
            );
            let mark = query(sqlx::AssertSqlSafe(mark))
                .bind(upload_days)
                .bind(keep_days);
            let mark = mark.bind(&account.0[..]).bind(&file.0[..]);
            let marked = !whole && mark.execute(&mut *tx).await?.rows_affected() > 0;
            tx.commit().await?;
            if marked {
                let links = links.unwrap_or_default();
                self.delete_marked(&mut alone, account, file, links).await?;
                purged.files += 1;
            }
        }
        Self::let_go(alone).await;
        Ok(purged)
    }

    /// Keeps a second `purge` and `restored` out until the connection ends. Else the
    /// slower `purge` could delete a file that came back after the faster one, or
    /// one that got new days from `restored`. So `purge` does everything through
    /// this connection, and stops when it is lost.
    pub(crate) async fn alone(&self) -> Result<PgConnection> {
        let mut alone = self.pool.acquire().await?.detach();
        let lock = query_scalar("SELECT pg_try_advisory_lock('files'::regclass::oid::bigint)");
        if !lock.fetch_one(&mut alone).await? {
            return Err(Failure::Busy);
        }
        Ok(alone)
    }

    /// Without this, Postgres frees the lock only when it notices that the connection
    /// is gone, and the next command can come before that.
    pub(crate) async fn let_go(mut alone: PgConnection) {
        let unlock = query("SELECT pg_advisory_unlock('files'::regclass::oid::bigint)");
        // A connection that is lost has no lock any more, and the work is done.
        let _ = unlock.execute(&mut alone).await;
    }

    async fn found(&self) -> Result<HashMap<(AccountId, FileId), Found>> {
        let mut found: HashMap<_, Found> = HashMap::new();
        for object in self.in_store(|files| files.list("")).await? {
            let mut names = object.name.split('/');
            let mut name = || names.next().unwrap_or_default();
            let (account, file) = (AccountId::from_text(name()), FileId::from_text(name()));
            if let (Some(account), Some(file), Ok(index)) = (account, file, name().parse()) {
                let file = found.entry((account, file)).or_default();
                file.parts.insert(index, object.size);
                file.newest = object.written_at.max(std::mem::take(&mut file.newest));
            }
        }
        Ok(found)
    }

    /// Files of deleted accounts go at once. Others that the database does not
    /// know are from after a backup, and a device can still name them.
    async fn purge_unknown(
        &self,
        alone: &mut PgConnection,
        found: &HashMap<(AccountId, FileId), Found>,
        waits: bool,
        keep_days: i64,
    ) -> Result<u64> {
        self.log_removals().await?;
        let removals = removals::read(&self.removal_log)?.into_iter();
        let gone: HashSet<_> = removals
            .filter_map(|removal| match removal {
                Removal::Account(account) => Some(account),
                _ => None,
            })
            .collect();
        let known = query("SELECT account_id, id FROM files").fetch_all(&mut *alone);
        let known = known.await?.into_iter().map(|row| {
            let account = AccountId(id(&row, "account_id")?);
            Ok((account, FileId(id(&row, "id")?)))
        });
        let known: HashSet<_> = known.collect::<Result<_>>()?;
        let mut deleted = 0;
        for (&(account, file), found) in found.iter().filter(|(name, _)| !known.contains(name)) {
            let old = "SELECT $1::timestamptz < now() - make_interval(days => $2::int)";
            let old = query_scalar(old).bind(&found.newest).bind(keep_days);
            let old = !waits && old.fetch_one(&mut *alone).await?;
            let links = self.files()?.deletions(account, file, &found.parts);
            let mut tx = alone.begin().await?;
            if lock(&mut tx, &account.0).await?.is_none() {
                tx.rollback().await?;
                if old || gone.contains(&account) {
                    self.in_store(move |files| files.delete(&links)).await?;
                    deleted += 1;
                }
            } else if old {
                let mark = "INSERT INTO files (account_id, id, size, deleting_since)
                     VALUES ($1, $2, 0, now()) ON CONFLICT DO NOTHING";
                let mark = query(mark).bind(&account.0[..]).bind(&file.0[..]);
                let marked = mark.execute(&mut *tx).await?.rows_affected() > 0;
                tx.commit().await?;
                if marked {
                    self.delete_marked(alone, account, file, links).await?;
                    deleted += 1;
                }
            }
        }
        Ok(deleted)
    }

    async fn delete_marked(
        &self,
        alone: &mut PgConnection,
        account: AccountId,
        file: FileId,
        links: Vec<String>,
    ) -> Result<()> {
        self.in_store(move |files| files.delete(&links)).await?;
        let row = "DELETE FROM files
             WHERE account_id = $1 AND id = $2 AND deleting_since IS NOT NULL";
        let row = query(row).bind(&account.0[..]).bind(&file.0[..]);
        row.execute(alone).await?;
        Ok(())
    }
}

/// The backup ended during a purge. From now on, what the store has of that file is like any part
/// that the database does not know.
async fn forget_marks_from_before_a_restore(alone: &mut PgConnection) -> Result<()> {
    let old = "DELETE FROM files USING server
         WHERE deleting_since < restored_at AND deleting_since < now() - interval '1 hour'";
    query(old).execute(alone).await?;
    Ok(())
}
