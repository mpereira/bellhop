//! The files of an account: a row for each one here, and the encrypted parts in
//! a store that speaks S3. Devices send and get the parts straight from there.

use std::collections::{HashMap, HashSet};
use std::fmt::Display;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, ensure};
use bellhop_protocol::file::Padded;
use bellhop_protocol::ids::{AccountId, FileId, PartHash, Token};
use bellhop_protocol::wire::{FileCall, Refusal};
use rusty_s3::actions::{DeleteObject, GetObject, ListObjectsV2, PutObject, S3Action};
use rusty_s3::{Bucket, Credentials, UrlStyle};
use serde::Deserialize;
use sqlx::{PgConnection, Row as _, query, query_scalar};

use crate::store::{Failure, Result, Session, Store, id, signed, unsigned};

/// The longest that S3 lets a link work.
const LONGEST_LINK: u32 = 604_800;

/// The section `[files]` of the config. Without it the server takes no files. It
/// holds a secret, so it has no `Debug`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilesConfig {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key: String,
    pub secret_key: String,
    /// For one request of the server to the store.
    pub timeout_seconds: u64,
    /// The largest file, with its padding.
    pub file_bytes: u64,
    /// For all files of an account that a record holds or that are on their way.
    pub account_file_bytes: u64,
    /// For these and the ones that wait for `purge`. Else somebody could fill the
    /// store with files that they add and delete.
    pub account_stored_bytes: u64,
    /// An unfinished file gets no more upload links after this.
    pub upload_days: u32,
    pub upload_link_seconds: u32,
    pub download_link_seconds: u32,
    /// A file stays in the store this long after the last record let go of it.
    /// No backup that is older may be restored.
    pub file_keep_days: u32,
}

/// An object in the store.
pub(crate) struct Object {
    pub name: String,
    pub size: u64,
    /// In the store's words, such as `2026-12-24T18:00:00.000Z`.
    pub written_at: String,
}

/// The parts of a file that the store has, with their sizes.
pub(crate) type Parts = HashMap<u32, u64>;

/// What the store had, and when it was asked, in the words of the database.
#[derive(Default)]
pub(crate) struct Seen {
    parts: Parts,
    at: String,
}

pub(crate) struct Files {
    pub config: FilesConfig,
    bucket: Bucket,
    credentials: Credentials,
    agent: ureq::Agent,
}

/// The parts of a file among objects of the store.
fn parts(folder: &str, objects: &[Object]) -> Parts {
    let part = |it: &Object| Some((it.name.strip_prefix(folder)?.parse().ok()?, it.size));
    objects.iter().filter_map(part).collect()
}

pub(crate) fn object(account: AccountId, file: FileId, part: impl Display) -> String {
    format!("{}/{}/{part}", account.to_text(), file.to_text())
}

impl Files {
    pub fn new(config: &FilesConfig) -> anyhow::Result<Self> {
        for seconds in [config.upload_link_seconds, config.download_link_seconds] {
            ensure!(
                (1..=LONGEST_LINK).contains(&seconds),
                "a link must work for 1 to {LONGEST_LINK} seconds"
            );
        }
        ensure!(
            config.file_keep_days >= 8,
            "file_keep_days must be above 7, because a link can work that long"
        );
        ensure!(
            config.timeout_seconds > 0,
            "timeout_seconds must be above 0"
        );
        let endpoint = config.endpoint.parse().context("endpoint")?;
        let (name, region) = (config.bucket.clone(), config.region.clone());
        let timeout = Duration::from_secs(config.timeout_seconds);
        Ok(Self {
            bucket: Bucket::new(endpoint, UrlStyle::Path, name, region).context("endpoint")?,
            credentials: Credentials::new(&config.access_key, &config.secret_key),
            agent: ureq::Agent::config_builder()
                .timeout_global(Some(timeout))
                .max_redirects(0)
                .build()
                .into(),
            config: config.clone(),
        })
    }

    fn upload_link(&self, object: &str, size: usize, hash: &PartHash) -> String {
        let mut put = PutObject::new(&self.bucket, Some(&self.credentials), object);
        for (name, value) in hash.headers(size) {
            put.headers_mut().insert(name, value);
        }
        put.sign(seconds(self.config.upload_link_seconds)).into()
    }

    fn download_link(&self, object: &str) -> String {
        let get = GetObject::new(&self.bucket, Some(&self.credentials), object);
        get.sign(seconds(self.config.download_link_seconds)).into()
    }

    /// The links that delete these parts, for `purge`. It makes them before it marks
    /// the file, and they end before another run takes the file up. So the store
    /// refuses one that comes later, when a device can have sent the file again.
    pub(crate) fn deletions(&self, account: AccountId, file: FileId, parts: &Parts) -> Vec<String> {
        let sign = |part| {
            let name = object(account, file, part);
            let delete = DeleteObject::new(&self.bucket, Some(&self.credentials), &name);
            delete.sign(Duration::from_mins(30)).into()
        };
        parts.keys().map(sign).collect()
    }

    pub(crate) fn delete(&self, links: &[String]) -> anyhow::Result<()> {
        for link in links {
            self.agent.delete(link).call()?;
        }
        Ok(())
    }

    /// What is below a prefix, from as many pages as it takes.
    pub(crate) fn list(&self, prefix: &str) -> anyhow::Result<Vec<Object>> {
        let mut found = Vec::new();
        let mut next = None;
        loop {
            let mut list = ListObjectsV2::new(&self.bucket, Some(&self.credentials));
            list.with_prefix(prefix);
            if let Some(next) = next {
                list.with_continuation_token(next);
            }
            let link = list.sign(Duration::from_mins(5));
            let mut answer = self.agent.get(link.as_str()).call()?;
            // Else a redirect to somewhere else would be an empty list.
            ensure!(answer.status() == 200, "status {}", answer.status());
            let text = answer.body_mut().read_to_string()?;
            let page = ListObjectsV2::parse_response(&text)?;
            for it in page.contents {
                found.push(Object {
                    name: it.key,
                    size: it.size.context("a part without a size")?,
                    written_at: it.last_modified.unwrap_or_default(),
                });
            }
            next = page.next_continuation_token;
            if next.is_none() {
                return Ok(found);
            }
        }
    }
}

fn seconds(seconds: u32) -> Duration {
    Duration::from_secs(seconds.into())
}

/// The row of a file.
struct Known {
    size: Padded,
    finished: bool,
    /// Whether it is young enough for more upload links.
    open: bool,
}

impl Store {
    pub(crate) fn files(&self) -> Result<&Arc<Files>> {
        self.files.as_ref().ok_or(Refusal::BadRequest.into())
    }

    /// The parts that the store has now, for a call that depends on them. This
    /// comes before the account is locked, because the store can be slow.
    pub(crate) async fn parts(&self, token: &Token, call: &FileCall) -> Result<Seen> {
        if matches!(call, FileCall::Upload { .. } | FileCall::Download { .. }) {
            return Ok(Seen::default());
        }
        let account = self.account(token).await?.ok_or(Refusal::Unauthorized)?;
        let folder = object(account, call.file(), "");
        let at = query_scalar("SELECT clock_timestamp()::text").fetch_one(&self.pool);
        let at = at.await?;
        let parts = self.in_store(move |files| Ok(parts(&folder, &files.list(&folder)?)));
        let parts = parts.await?;
        Ok(Seen { parts, at })
    }

    /// Asks the store, which can be slow, on a thread that may wait.
    pub(crate) async fn in_store<T: Send + 'static>(
        &self,
        ask: impl FnOnce(&Files) -> anyhow::Result<T> + Send + 'static,
    ) -> Result<T> {
        let files = Arc::clone(self.files()?);
        let answer = tokio::task::spawn_blocking(move || ask(&files)).await;
        answer.map_err(Into::into).flatten().map_err(Failure::Files)
    }

    async fn known(
        &self,
        tx: &mut PgConnection,
        session: &Session,
        file: FileId,
    ) -> Result<Option<Known>> {
        let row = query(
            "SELECT size, deleting_since IS NOT NULL AS deleting, finished_at IS NOT NULL AS finished,
                    created_at > now() - make_interval(days => $3::int) AS open
             FROM files WHERE account_id = $1 AND id = $2",
        )
        .bind(&session.account.0[..])
        .bind(&file.0[..])
        .bind(signed(self.files()?.config.upload_days)?)
        .fetch_optional(tx)
        .await?;
        row.map(|row| {
            if row.try_get("deleting")? {
                return Err(Refusal::NoFile.into());
            }
            Ok(Known {
                size: Padded::of(unsigned(&row, "size")?),
                finished: row.try_get("finished")?,
                open: row.try_get("open")?,
            })
        })
        .transpose()
    }

    /// Answers which parts are missing.
    pub(crate) async fn reserve(
        &self,
        tx: &mut PgConnection,
        session: &Session,
        (file, size): (FileId, Padded),
        seen @ Seen { parts: there, at }: &Seen,
    ) -> Result<Vec<u32>> {
        let known = self.known(tx, session, file).await?;
        if let Some(known) = &known {
            if known.size != size {
                return Err(Refusal::BadRequest.into());
            }
            if known.finished {
                return self.lose(tx, session, (file, size), seen).await;
            }
        }
        // A file that is all there adds nothing, so its size does not matter. The
        // first look is at the number, because a false size can have many parts.
        let few = (size.parts()).is_none_or(|parts| there.len() < parts as usize);
        let is_new = known.is_none() && (few || !size.missing(there).is_empty());
        if is_new && size.bytes() > self.files()?.config.file_bytes {
            return Err(Refusal::TooLarge.into());
        }
        let missing = size.missing(there);
        if known.is_none() {
            // As above: what is all there adds nothing.
            if !missing.is_empty() {
                self.check_room(tx, session, (file, size)).await?;
            }
            // The time after the account is locked: see `finish`.
            let reserve = "INSERT INTO files (account_id, id, size, created_at)
                 VALUES ($1, $2, $3, clock_timestamp())";
            query(reserve)
                .bind(&session.account.0[..])
                .bind(&file.0[..])
                .bind(signed(size.bytes())?)
                .execute(tx)
                .await?;
        } else if there.is_empty() {
            // Nobody sent anything, so this is the first try. After a restore,
            // the device with the bytes can be the last one to come. A part can
            // have arrived since the store was asked, so that time counts.
            let again = "UPDATE files SET created_at = greatest(created_at, $3::timestamptz)
                 WHERE account_id = $1 AND id = $2";
            query(again)
                .bind(&session.account.0[..])
                .bind(&file.0[..])
                .bind(at)
                .execute(tx)
                .await?;
        } else if known.is_some_and(|known| !known.open) && !missing.is_empty() {
            return Err(Refusal::NoFile.into());
        }
        Ok(missing)
    }

    /// A finished file that lost parts in the store goes up again, and its records stay as they
    /// are. A store that is down gives no list, so it never comes here.
    async fn lose(
        &self,
        tx: &mut PgConnection,
        session: &Session,
        (file, size): (FileId, Padded),
        Seen { parts: there, at }: &Seen,
    ) -> Result<Vec<u32>> {
        let missing = size.missing(there);
        // A list from before the last part arrived says nothing. The parts that are left take room.
        let lose = "UPDATE files
             SET finished_at = NULL, created_at = clock_timestamp(),
                 links_until = CASE WHEN $5 THEN greatest(links_until, clock_timestamp()) ELSE links_until END
             WHERE account_id = $1 AND id = $2 AND finished_at < $3::timestamptz AND $4";
        let lose = query(lose).bind(&session.account.0[..]).bind(&file.0[..]);
        let lose = (lose.bind(at).bind(!missing.is_empty())).bind(!there.is_empty());
        let is_lost = lose.execute(tx).await?.rows_affected() > 0;
        Ok(if is_lost { missing } else { Vec::new() })
    }

    /// Whether the file store has all of a file now, also one that was finished. It
    /// writes nothing, so a device can ask about a file that nobody sends.
    pub(crate) async fn is_whole(
        &self,
        tx: &mut PgConnection,
        session: &Session,
        (file, size): (FileId, Padded),
        there: &Seen,
    ) -> Result<bool> {
        // Nobody can name a file that is being deleted.
        self.known(tx, session, file).await?;
        Ok(size.is_whole(&there.parts))
    }

    async fn check_room(
        &self,
        tx: &mut PgConnection,
        session: &Session,
        (file, size): (FileId, Padded),
    ) -> Result<()> {
        // A record lets go of a file after it was finished. One that had no part a
        // day after its last link, as in `purge`, can be lost for good, and may not
        // take room for ever.
        let row = query(
            "SELECT coalesce(sum(size), 0)::bigint AS stored,
                    coalesce(sum(size) FILTER (WHERE (free_since > finished_at) IS NOT TRUE), 0)::bigint AS used
             FROM files WHERE account_id = $1 AND id <> $2
             AND (finished_at IS NOT NULL OR links_until + interval '1 day' > created_at)",
        );
        let row = row.bind(&session.account.0[..]).bind(&file.0[..]);
        let row = row.fetch_one(tx).await?;
        let config = &self.files()?.config;
        for (column, most) in [
            ("used", config.account_file_bytes),
            ("stored", config.account_stored_bytes),
        ] {
            if unsigned::<u64>(&row, column)?.saturating_add(size.bytes()) > most {
                return Err(Refusal::AccountFull.into());
            }
        }
        Ok(())
    }

    /// Answers one link for each part, in the same order.
    pub(crate) async fn links(
        &self,
        tx: &mut PgConnection,
        session: &Session,
        call: &FileCall,
    ) -> Result<Vec<String>> {
        let file = call.file();
        let known = (self.known(tx, session, file).await?).ok_or(Refusal::NoFile)?;
        let files = self.files()?;
        let object = |index: u32| object(session.account, file, index);
        let size = |index| Ok(known.size.sealed(index).ok_or(Refusal::BadRequest)?);
        match call {
            FileCall::Download { parts, .. } if known.finished => {
                let link = |index: &u32| size(*index).map(|_| files.download_link(&object(*index)));
                parts.iter().map(link).collect()
            }
            FileCall::Upload { .. } if known.finished => Ok(Vec::new()),
            FileCall::Upload { parts, .. } if known.open => {
                // It was all there when it was reserved, and `purge` came since.
                self.check_room(tx, session, (file, known.size)).await?;
                let link = |(index, hash): &(u32, PartHash)| {
                    Ok(files.upload_link(&object(*index), size(*index)?, hash))
                };
                let links = parts.iter().map(link).collect();
                // The time after the links were made, and not the one at which this
                // transaction began, because it may have waited for the account.
                query(
                    "UPDATE files SET links_until =
                        greatest(links_until, clock_timestamp() + make_interval(secs => $3))
                     WHERE account_id = $1 AND id = $2",
                )
                .bind(&session.account.0[..])
                .bind(&file.0[..])
                .bind(f64::from(files.config.upload_link_seconds))
                .execute(tx)
                .await?;
                links
            }
            _ => Err(Refusal::NoFile.into()),
        }
    }

    pub(crate) async fn finish(
        &self,
        tx: &mut PgConnection,
        session: &Session,
        file: FileId,
        there: &Seen,
    ) -> Result<()> {
        let known = (self.known(tx, session, file).await?).ok_or(Refusal::NoFile)?;
        if known.finished {
            // A device still wants a file that no record has named yet.
            let again = "UPDATE files SET finished_at = now(), free_since = now()
                 WHERE account_id = $1 AND id = $2 AND free_since = finished_at";
            let again = query(again).bind(&session.account.0[..]).bind(&file.0[..]);
            again.execute(tx).await?;
            return Ok(());
        }
        if !known.size.missing(&there.parts).is_empty() {
            return Err(Refusal::Unfinished.into());
        }
        // `purge` can have deleted the parts since, and a device reserved the file
        // again. Then what the store had says nothing about the new row.
        let finish = query(
            "UPDATE files SET finished_at = now(), free_since = now()
             WHERE account_id = $1 AND id = $2 AND created_at <= $3::timestamptz",
        )
        .bind(&session.account.0[..])
        .bind(&file.0[..])
        .bind(&there.at);
        if finish.execute(&mut *tx).await?.rows_affected() == 0 {
            return Err(Refusal::Unfinished.into());
        }
        // Records still name one that the store had lost.
        note_holds(tx, session.account, &[file.0.to_vec()]).await
    }

    /// The ones of these files that a record may name.
    pub(crate) async fn finished(
        &self,
        tx: &mut PgConnection,
        session: &Session,
        files: &[Vec<u8>],
    ) -> Result<HashSet<FileId>> {
        if self.files.is_none() || files.is_empty() {
            return Ok(HashSet::new());
        }
        let found = query(
            "SELECT id FROM files
             WHERE account_id = $1 AND id = ANY($2) AND finished_at IS NOT NULL
             AND deleting_since IS NULL",
        );
        let found = found.bind(&session.account.0[..]).bind(files);
        let found = found.fetch_all(tx).await?;
        found.iter().map(|row| Ok(FileId(id(row, "id")?))).collect()
    }
}

/// The files that a record holds and that the store does not have. A device without one asks for
/// a look into the store, so there are only a few at once. Each sync gets others, so one that no
/// device has holds up none of the rest.
pub(crate) async fn lost_files(tx: &mut PgConnection, account: AccountId) -> Result<Vec<FileId>> {
    let lost = query(
        "SELECT file_id FROM records WHERE account_id = $1 AND file_id IS NOT NULL
         AND NOT EXISTS (SELECT FROM files
             WHERE account_id = $1 AND id = file_id AND finished_at IS NOT NULL)
         GROUP BY file_id ORDER BY random() LIMIT 100",
    );
    let lost = lost.bind(&account.0[..]).fetch_all(tx).await?;
    let lost = lost.iter().map(|row| Ok(FileId(id(row, "file_id")?)));
    lost.collect()
}

/// Notes for each of these files whether a record holds it, after the records
/// have changed and in the same transaction.
pub(crate) async fn note_holds(
    tx: &mut PgConnection,
    account: AccountId,
    files: &[Vec<u8>],
) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    query(
        "UPDATE files SET free_since = CASE
             WHEN EXISTS (SELECT FROM records WHERE account_id = $1 AND file_id = files.id)
             THEN NULL ELSE coalesce(free_since, now()) END
         WHERE account_id = $1 AND id = ANY($2)",
    )
    .bind(&account.0[..])
    .bind(files)
    .execute(tx)
    .await?;
    Ok(())
}
