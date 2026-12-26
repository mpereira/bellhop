//! Queries for the devices of an account: adding and removing them, the
//! change of keys, and the pairings.

use std::collections::BTreeMap;

use bellhop_protocol::ids::{AccountId, Bytes, DeviceId, PairingId, TokenHash};
use bellhop_protocol::wire::{
    FinishPairing, NewDevice, OpenedPairing, PairingState, RaiseEpoch, Refusal,
};
use sqlx::{PgConnection, Row as _, query};

use crate::removals::{self, Removal};
use crate::store::{Result, Session, Store, id, unsigned};

impl Store {
    pub(crate) async fn raise(
        &self,
        tx: &mut PgConnection,
        session: &Session,
        raise: &RaiseEpoch,
    ) -> Result<Vec<&'static str>> {
        raise.check(
            session.key_epoch,
            &devices(tx, session).await?,
            session.device,
            // Whoever has only the words left can get back into a full account.
            self.account_devices * (1 + usize::from(session.recovery)),
            self.limits.record_bytes,
        )?;
        // Before the first write, because Postgres keeps room for one that ends in
        // a refusal too. The words have a number of their own. Else a stolen device
        // could use it up, and keep the user from removing it.
        let who = (session.account, session.recovery);
        self.changes.count(&[(who, self.account_changes_per_day)])?;
        // Before the removal, so that nobody gets the token of a device that
        // the log keeps out.
        if let Some(new) = &raise.add {
            insert(tx, session.account, new, raise.to).await?;
        }
        let gone: Vec<Vec<u8>> = raise.remove.iter().map(|id| id.0.to_vec()).collect();
        let removed = query(
            "DELETE FROM devices WHERE account_id = $1 AND id = ANY($2)
             RETURNING token_hash, recovery",
        )
        .bind(&session.account.0[..])
        .bind(gone)
        .fetch_all(&mut *tx)
        .await?;
        let (mut gone, mut devices) = (Vec::new(), Vec::new());
        for row in &removed {
            let token = TokenHash(id(row, "token_hash")?);
            gone.push(token);
            // Without the new words, the old ones have to stay.
            if !row.try_get::<bool, _>("recovery")? {
                devices.push(token);
            }
        }
        for (device, sealed) in &raise.bundles {
            query(
                "UPDATE devices SET bundle = $3, bundle_epoch = $4
                 WHERE account_id = $1 AND id = $2",
            )
            .bind(&session.account.0[..])
            .bind(&device.0[..])
            .bind(&sealed.0)
            .bind(i64::from(raise.to))
            .execute(&mut *tx)
            .await?;
        }
        query("UPDATE accounts SET key_epoch = $2 WHERE id = $1")
            .bind(&session.account.0[..])
            .bind(i64::from(raise.to))
            .execute(&mut *tx)
            .await?;
        let words =
            query("SELECT id, token_hash, bundle FROM devices WHERE account_id = $1 AND recovery")
                .bind(&session.account.0[..])
                .fetch_all(&mut *tx)
                .await?;
        let words = words.iter().map(|row| {
            Ok(NewDevice {
                id: DeviceId(id(row, "id")?),
                token: TokenHash(id(row, "token_hash")?),
                recovery: true,
                bundle: Bytes(row.try_get("bundle")?),
            })
        });
        let removal = Removal::Epoch {
            account: session.account,
            key_epoch: raise.to,
            gone,
            words: words.collect::<Result<_>>()?,
        };
        self.note(tx, &removal).await?;
        let mut events = vec!["a device was removed"; devices.len()];
        if session.recovery {
            events.insert(0, "the recovery words were used");
        }
        if let Some(new) = &raise.add {
            events.push(if new.recovery {
                "an account got new recovery words"
            } else {
                "a device was added"
            });
        }
        // Last, because nobody takes this line back.
        if !devices.is_empty() {
            let asked = Removal::Asked {
                account: session.account,
                key_epoch: raise.to,
                gone: devices,
            };
            removals::append(&self.removal_log, &asked.line()?)?;
        }
        Ok(events)
    }

    pub(crate) async fn read_pairing(&self, pairing: PairingId) -> Result<PairingState> {
        let read = || {
            let messages = "SELECT join_message, answer_message, finish_message FROM pairings
                 WHERE id = $1 AND (expires_at > now()) IS NOT FALSE";
            let messages = query(messages).bind(&pairing.0[..]);
            messages.fetch_optional(&self.pool)
        };
        let mut row = read().await?;
        if row.is_none() {
            // Another device can be about to finish it. After this, either the pairing is
            // finished, or it never will be, and the new device can throw its code away.
            query("DELETE FROM pairings WHERE id = $1 AND expires_at <= now()")
                .bind(&pairing.0[..])
                .execute(&self.pool)
                .await?;
            row = read().await?;
        }
        let row = row.ok_or(Refusal::PairingClosed)?;
        let message = |column| -> Result<Option<Bytes>> {
            Ok(row.try_get::<Option<Vec<u8>>, _>(column)?.map(Bytes))
        };
        Ok(PairingState {
            join: message("join_message")?,
            answer: message("answer_message")?,
            finish: message("finish_message")?,
        })
    }

    pub(crate) async fn join_pairing(&self, pairing: PairingId, message: &Bytes) -> Result<()> {
        let joined = query(
            "UPDATE pairings SET join_message = $2
             WHERE id = $1 AND expires_at > now() AND join_message IS NULL",
        )
        .bind(&pairing.0[..])
        .bind(&message.0)
        .execute(&self.pool)
        .await?;
        // The same message again is a retry.
        if joined.rows_affected() == 1
            || self.read_pairing(pairing).await?.join.as_ref() == Some(message)
        {
            Ok(())
        } else {
            Err(Refusal::PairingClosed.into())
        }
    }

    pub(crate) async fn open_pairing(
        &self,
        tx: &mut PgConnection,
        session: &Session,
    ) -> Result<OpenedPairing> {
        let pairing = OpenedPairing {
            id: PairingId::random(),
            seconds: self.pairing_seconds.into(),
        };
        // Whoever starts again has lost the code of the last one.
        query(
            "DELETE FROM pairings
             WHERE account_id = $1 AND (finish_message IS NULL OR expires_at <= now())",
        )
        .bind(&session.account.0[..])
        .execute(&mut *tx)
        .await?;
        query(
            "INSERT INTO pairings (id, account_id, expires_at)
             VALUES ($1, $2, now() + make_interval(secs => $3))",
        )
        .bind(&pairing.id.0[..])
        .bind(&session.account.0[..])
        .bind(f64::from(self.pairing_seconds))
        .execute(tx)
        .await?;
        Ok(pairing)
    }

    pub(crate) async fn finish_pairing(
        &self,
        tx: &mut PgConnection,
        session: &Session,
        pairing: PairingId,
        finish: &FinishPairing,
    ) -> Result<Vec<&'static str>> {
        let new = finish.raise.add.as_ref().ok_or(Refusal::BadRequest)?;
        let finished = query(
            "UPDATE pairings SET finish_message = $3, device_id = $4, expires_at = NULL
             WHERE id = $1 AND account_id = $2 AND expires_at > now()
               AND answer_message IS NOT NULL AND finish_message IS NULL",
        )
        .bind(&pairing.0[..])
        .bind(&session.account.0[..])
        .bind(&finish.message.0)
        .bind(&new.id.0[..])
        .execute(&mut *tx)
        .await?;
        one_row(finished.rows_affected())?;
        self.raise(tx, session, &finish.raise).await
    }
}

/// Lets a new device sign in.
pub(crate) async fn insert(
    tx: &mut PgConnection,
    account: AccountId,
    new: &NewDevice,
    key_epoch: u32,
) -> Result<()> {
    let added = query(
        "INSERT INTO devices (account_id, id, token_hash, recovery, bundle, bundle_epoch)
         VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING",
    )
    .bind(&account.0[..])
    .bind(&new.id.0[..])
    .bind(&new.token.0[..])
    .bind(new.recovery)
    .bind(&new.bundle.0)
    .bind(i64::from(key_epoch))
    .execute(tx)
    .await?;
    if added.rows_affected() == 1 {
        Ok(())
    } else {
        Err(Refusal::BadRequest.into())
    }
}

/// Puts the recovery words of the newest log entry back. When the log missed a removal, another account can still have the same words,
/// and keeps them. That must not stop the restore for everybody.
pub(crate) async fn restore_words(
    tx: &mut PgConnection,
    account: AccountId,
    words: &NewDevice,
    key_epoch: u32,
) -> Result<()> {
    query(
        "INSERT INTO devices (account_id, id, token_hash, recovery, bundle, bundle_epoch)
         SELECT id, $2, $3, true, $4, $5 FROM accounts WHERE id = $1 ON CONFLICT DO NOTHING",
    )
    .bind(&account.0[..])
    .bind(&words.id.0[..])
    .bind(&words.token.0[..])
    .bind(&words.bundle.0)
    .bind(i64::from(key_epoch))
    .execute(tx)
    .await?;
    Ok(())
}

pub(crate) async fn answer_pairing(
    tx: &mut PgConnection,
    session: &Session,
    pairing: PairingId,
    message: &Bytes,
) -> Result<()> {
    let answered = query(
        "UPDATE pairings SET answer_message = $3
         WHERE id = $1 AND account_id = $2 AND (expires_at > now()) IS NOT FALSE
           AND join_message IS NOT NULL AND coalesce(answer_message, $3) = $3",
    )
    .bind(&pairing.0[..])
    .bind(&session.account.0[..])
    .bind(&message.0)
    .execute(tx)
    .await?;
    one_row(answered.rows_affected())
}

fn one_row(changed: u64) -> Result<()> {
    if changed == 1 {
        Ok(())
    } else {
        Err(Refusal::PairingClosed.into())
    }
}

pub(crate) async fn devices(tx: &mut PgConnection, session: &Session) -> Result<Vec<DeviceId>> {
    query("SELECT id FROM devices WHERE account_id = $1 ORDER BY id")
        .bind(&session.account.0[..])
        .fetch_all(tx)
        .await?
        .iter()
        .map(|row| Ok(DeviceId(id(row, "id")?)))
        .collect()
}

/// The day of each device's last sync, in days since 1970.
pub(crate) async fn last_synced(
    tx: &mut PgConnection,
    account: AccountId,
) -> Result<BTreeMap<DeviceId, u32>> {
    query(
        "SELECT id, (last_synced - DATE '1970-01-01')::bigint AS day FROM devices
         WHERE account_id = $1 AND last_synced IS NOT NULL AND NOT recovery",
    )
    .bind(&account.0[..])
    .fetch_all(tx)
    .await?
    .iter()
    .map(|row| Ok((DeviceId(id(row, "id")?), unsigned(row, "day")?)))
    .collect()
}
