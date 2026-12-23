//! Queries for the devices of an account: adding and removing them, the
//! change of keys, and the slots in which two devices pair.

use std::collections::HashSet;

use bellhop_protocol::ids::{AccountId, Bytes, DeviceId, SlotId, TokenHash};
use bellhop_protocol::wire::{AddDevice, FinishPairing, RaiseEpoch, Refusal, Slot, SlotState};
use sqlx::{PgConnection, Row as _, query};

use crate::removals::{self, Removal};
use crate::store::{Result, Session, Store, id};

impl Store {
    pub(crate) async fn add(
        &self,
        tx: &mut PgConnection,
        session: &Session,
        add: &AddDevice,
        recovery: bool,
    ) -> Result<()> {
        let new = &add.device;
        let known = query("SELECT account_id, id FROM devices WHERE token_hash = $1")
            .bind(&new.token.0[..])
            .fetch_optional(&mut *tx)
            .await?;
        if let Some(known) = known {
            let same = AccountId(id(&known, "account_id")?) == session.account
                && DeviceId(id(&known, "id")?) == new.id;
            return if same {
                Ok(())
            } else {
                Err(Refusal::BadRequest.into())
            };
        }
        if add.key_epoch != session.key_epoch {
            return Err(Refusal::EpochChanged.into());
        }
        if new.bundle.0.len() > self.limits.record_bytes {
            return Err(Refusal::TooLarge.into());
        }
        let there = devices(tx, session).await?;
        if there.contains(&new.id) {
            return Err(Refusal::BadRequest.into());
        }
        if there.len() as u64 >= self.account_devices {
            return Err(Refusal::TooManyDevices.into());
        }
        query(
            "INSERT INTO devices (account_id, id, token_hash, recovery, bundle, bundle_epoch,
                                  bundle_from)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(&session.account.0[..])
        .bind(&new.id.0[..])
        .bind(&new.token.0[..])
        .bind(recovery)
        .bind(&new.bundle.0)
        .bind(i64::from(session.key_epoch))
        .bind(&session.device.0[..])
        .execute(tx)
        .await?;
        Ok(())
    }

    pub(crate) async fn raise(
        &self,
        tx: &mut PgConnection,
        session: &Session,
        raise: &RaiseEpoch,
    ) -> Result<()> {
        if raise.to <= raise.from || raise.remove.contains(&session.device) {
            return Err(Refusal::BadRequest.into());
        }
        if raise.from != session.key_epoch {
            return Err(Refusal::EpochChanged.into());
        }
        let mut staying: HashSet<_> = devices(tx, session).await?.into_iter().collect();
        staying.retain(|id| !raise.remove.contains(id));
        let named: HashSet<_> = raise.bundles.iter().map(|(id, _)| *id).collect();
        if staying != named || named.len() != raise.bundles.len() {
            return Err(Refusal::DevicesChanged.into());
        }
        let gone: Vec<Vec<u8>> = raise.remove.iter().map(|id| id.0.to_vec()).collect();
        let removed = query(
            "DELETE FROM devices WHERE account_id = $1 AND id = ANY($2) RETURNING token_hash",
        )
        .bind(&session.account.0[..])
        .bind(gone)
        .fetch_all(&mut *tx)
        .await?;
        let mut log = vec![Removal::Epoch {
            account: session.account,
            key_epoch: raise.to,
        }];
        for row in &removed {
            log.push(Removal::Device(TokenHash(id(row, "token_hash")?)));
        }
        for (device, sealed) in &raise.bundles {
            query(
                "UPDATE devices SET bundle = $3, bundle_epoch = $4, bundle_from = $5
                 WHERE account_id = $1 AND id = $2",
            )
            .bind(&session.account.0[..])
            .bind(&device.0[..])
            .bind(&sealed.0)
            .bind(i64::from(raise.to))
            .bind(&session.device.0[..])
            .execute(&mut *tx)
            .await?;
        }
        query("UPDATE accounts SET key_epoch = $2 WHERE id = $1")
            .bind(&session.account.0[..])
            .bind(i64::from(raise.to))
            .execute(tx)
            .await?;
        // Before the commit: a removal that is only in the log does no harm,
        // and one that is only in the database would end with a restore.
        removals::append(&self.removal_log, &log)?;
        Ok(())
    }

    pub(crate) async fn read_pairing(&self, slot: SlotId) -> Result<SlotState> {
        let row = query(
            "SELECT join_message, answer_message, finish_message FROM pairings
             WHERE id = $1 AND expires_at > now()",
        )
        .bind(&slot.0[..])
        .fetch_optional(&self.pool)
        .await?
        .ok_or(Refusal::PairingClosed)?;
        let message = |column| -> Result<Option<Bytes>> {
            Ok(row.try_get::<Option<Vec<u8>>, _>(column)?.map(Bytes))
        };
        Ok(SlotState {
            join: message("join_message")?,
            answer: message("answer_message")?,
            finish: message("finish_message")?,
        })
    }

    pub(crate) async fn join_pairing(&self, slot: SlotId, message: &Bytes) -> Result<()> {
        // The message is small. The account's limit for a record is generous.
        if message.0.len() > self.limits.record_bytes {
            return Err(Refusal::TooLarge.into());
        }
        let joined = query(
            "UPDATE pairings SET join_message = $2
             WHERE id = $1 AND expires_at > now() AND coalesce(join_message, $2) = $2",
        )
        .bind(&slot.0[..])
        .bind(&message.0)
        .execute(&self.pool)
        .await?;
        one_row(joined.rows_affected())
    }

    pub(crate) async fn open_pairing(
        &self,
        tx: &mut PgConnection,
        session: &Session,
    ) -> Result<Slot> {
        let slot = Slot {
            id: SlotId::random(),
            seconds: self.pairing_seconds.into(),
        };
        query(
            "INSERT INTO pairings (id, account_id, expires_at)
             VALUES ($1, $2, now() + make_interval(secs => $3))",
        )
        .bind(&slot.id.0[..])
        .bind(&session.account.0[..])
        .bind(f64::from(self.pairing_seconds))
        .execute(tx)
        .await?;
        Ok(slot)
    }

    pub(crate) async fn finish_pairing(
        &self,
        tx: &mut PgConnection,
        session: &Session,
        slot: SlotId,
        finish: &FinishPairing,
    ) -> Result<()> {
        let finished = query(
            "UPDATE pairings SET finish_message = $3, device_id = $4
             WHERE id = $1 AND account_id = $2 AND expires_at > now()
               AND answer_message IS NOT NULL AND coalesce(device_id, $4) = $4",
        )
        .bind(&slot.0[..])
        .bind(&session.account.0[..])
        .bind(&finish.message.0)
        .bind(&finish.add.device.id.0[..])
        .execute(&mut *tx)
        .await?;
        one_row(finished.rows_affected())?;
        self.add(tx, session, &finish.add, false).await
    }
}

pub(crate) async fn answer_pairing(
    tx: &mut PgConnection,
    session: &Session,
    slot: SlotId,
    message: &Bytes,
) -> Result<()> {
    let answered = query(
        "UPDATE pairings SET answer_message = $3
         WHERE id = $1 AND account_id = $2 AND expires_at > now()
           AND join_message IS NOT NULL AND coalesce(answer_message, $3) = $3",
    )
    .bind(&slot.0[..])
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
