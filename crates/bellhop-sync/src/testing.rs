//! A server in memory, with the same rules as the real one.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, MutexGuard, PoisonError};

use bellhop_protocol::accept::{Admission, accept, admit};
use bellhop_protocol::ids::{
    AccountId, CollectionId, DeviceId, Generation, RecordId, Token, TokenHash,
};
use bellhop_protocol::wire::{
    Answer, Call, Changes, DeviceState, LastBatch, Limits, Refusal, Row, Version, WriteBatch,
    WriteResult,
};
use serde::Serialize;

use crate::transport::{CallError, Transport};

#[derive(Clone, Debug, Default)]
struct Account {
    counter: u64,
    key_epoch: u32,
    rows: BTreeMap<(CollectionId, RecordId), Row>,
}

#[derive(Clone, Debug)]
struct Device {
    id: DeviceId,
    account: AccountId,
    last_batch: Option<LastBatch>,
}

/// Everything that the server stores, for a restore to an earlier point.
#[derive(Clone, Debug)]
pub struct Database {
    generation: Generation,
    accounts: BTreeMap<AccountId, Account>,
    devices: HashMap<TokenHash, Device>,
}

/// What the server allows.
#[derive(Clone, Copy, Debug)]
pub struct MemoryLimits {
    pub request: Limits,
    pub page_rows: usize,
    pub account_records: usize,
    pub account_bytes: usize,
}

impl Default for MemoryLimits {
    fn default() -> Self {
        Self {
            request: Limits {
                batch_writes: 100,
                batch_bytes: 4 << 20,
                record_bytes: 1 << 20,
            },
            page_rows: 100,
            account_records: 100_000,
            account_bytes: 1 << 30,
        }
    }
}

#[derive(Debug)]
pub struct MemoryServer {
    database: Mutex<Database>,
    limits: MemoryLimits,
}

impl Default for MemoryServer {
    fn default() -> Self {
        Self::new(MemoryLimits::default())
    }
}

impl MemoryServer {
    #[must_use]
    pub fn new(limits: MemoryLimits) -> Self {
        Self {
            database: Mutex::new(Database {
                generation: Generation::random(),
                accounts: BTreeMap::new(),
                devices: HashMap::new(),
            }),
            limits,
        }
    }

    fn database(&self) -> MutexGuard<'_, Database> {
        self.database.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a device, and the account when there is none.
    pub fn add_device(&self, account: AccountId, token: &Token) {
        let mut database = self.database();
        database.accounts.entry(account).or_insert_with(|| Account {
            key_epoch: 1,
            ..Account::default()
        });
        database.devices.insert(
            token.hash(),
            Device {
                id: DeviceId::random(),
                account,
                last_batch: None,
            },
        );
    }

    #[must_use]
    pub fn backup(&self) -> Database {
        self.database().clone()
    }

    /// Goes back to a backup, as `bellhop-server restored` finishes it.
    pub fn restore(&self, backup: Database) {
        *self.database() = Database {
            generation: Generation::random(),
            ..backup
        };
    }

    /// Goes back to a backup without the command that has to follow.
    pub fn restore_and_forget_the_command(&self, backup: Database) {
        *self.database() = backup;
    }

    /// Every row of an account.
    #[must_use]
    pub fn rows(&self, account: AccountId) -> Vec<Row> {
        let database = self.database();
        database
            .accounts
            .get(&account)
            .map(|account| account.rows.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Lets a test play a hostile server.
    pub fn tamper(&self, account: AccountId, change: impl FnOnce(&mut Vec<Row>)) {
        let mut database = self.database();
        let Some(account) = database.accounts.get_mut(&account) else {
            return;
        };
        let mut rows: Vec<Row> = std::mem::take(&mut account.rows).into_values().collect();
        change(&mut rows);
        account.counter = rows
            .iter()
            .map(|row| row.seq)
            .fold(account.counter, u64::max);
        account.rows = rows
            .into_iter()
            .map(|row| ((row.collection, row.record), row))
            .collect();
    }

    /// Whether these bytes are anywhere in the database.
    #[must_use]
    pub fn holds(&self, bytes: &[u8]) -> bool {
        let database = self.database();
        let in_rows = database
            .accounts
            .values()
            .flat_map(|account| account.rows.values())
            .any(|row| row.ciphertext.0 == bytes);
        let text = serde_json::to_string(&bellhop_protocol::ids::Bytes(bytes.to_vec()));
        let batches: Vec<_> = database
            .devices
            .values()
            .map(|device| &device.last_batch)
            .collect();
        in_rows
            || text.is_ok_and(|text| {
                serde_json::to_string(&batches)
                    .is_ok_and(|all| all.contains(text.trim_matches('"')))
            })
    }

    fn answer(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, Refusal> {
        let mut database = self.database();
        let Database {
            generation,
            accounts,
            devices,
        } = &mut *database;
        let device = token
            .and_then(|token| devices.get_mut(&token.hash()))
            .ok_or(Refusal::Unauthorized)?;
        let account = accounts
            .get_mut(&device.account)
            .ok_or(Refusal::Unauthorized)?;
        let key_epoch = account.key_epoch;
        match call {
            Call::DeviceState => json(
                *generation,
                key_epoch,
                DeviceState {
                    device: device.id,
                    last_batch: device.last_batch.clone(),
                    limits: self.limits.request,
                },
            ),
            Call::Changes { after } => {
                let mut rows: Vec<Row> = account
                    .rows
                    .values()
                    .filter(|row| row.seq > *after)
                    .cloned()
                    .collect();
                rows.sort_by_key(|row| row.seq);
                let more = rows.len() > self.limits.page_rows;
                rows.truncate(self.limits.page_rows);
                let next = rows.last().map_or(*after, |row| row.seq);
                let changes = Changes {
                    rows,
                    next,
                    more,
                    head: account.counter,
                };
                json(*generation, key_epoch, changes)
            }
            Call::Write(batch) => {
                let results = self.write(*generation, account, device, batch)?;
                json(*generation, key_epoch, results)
            }
        }
    }

    fn write(
        &self,
        generation: Generation,
        account: &mut Account,
        device: &mut Device,
        batch: &WriteBatch,
    ) -> Result<Vec<WriteResult>, Refusal> {
        let limits = self.limits.request;
        let size = |ciphertext: &bellhop_protocol::ids::Bytes| ciphertext.0.len();
        let bytes: usize = batch.writes.iter().map(|w| size(&w.ciphertext)).sum();
        if batch.writes.len() > limits.batch_writes
            || (bytes > limits.batch_bytes && batch.writes.len() > 1)
            || batch
                .writes
                .iter()
                .any(|w| size(&w.ciphertext) > limits.record_bytes)
        {
            return Err(Refusal::TooLarge);
        }
        let digest = batch.digest();
        if let Admission::Repeated(results) = admit(device.last_batch.as_ref(), batch, &digest)? {
            return Ok(results);
        }
        if batch.generation != generation {
            return Err(Refusal::GenerationChanged);
        }
        let mut used: usize = account.rows.values().map(|row| size(&row.ciphertext)).sum();
        let mut results = Vec::new();
        for write in &batch.writes {
            let key = (write.collection, write.record);
            let old = account.rows.get(&key);
            let version = old.map(|row| Version {
                seq: row.seq,
                write_id: row.write_id,
            });
            if let Err(refused) = accept(version, account.key_epoch, write) {
                results.push(refused);
                continue;
            }
            let old_size = old.map_or(0, |row| size(&row.ciphertext));
            let new_size = size(&write.ciphertext);
            let full = (old.is_none() && account.rows.len() >= self.limits.account_records)
                || (new_size > old_size && used - old_size + new_size > self.limits.account_bytes);
            if full {
                results.push(WriteResult::Full);
                continue;
            }
            used = used - old_size + new_size;
            account.counter += 1;
            account.rows.insert(
                key,
                Row {
                    collection: write.collection,
                    record: write.record,
                    seq: account.counter,
                    write_id: write.write_id,
                    key_epoch: write.key_epoch,
                    deleted: write.deleted,
                    ciphertext: write.ciphertext.clone(),
                    generation,
                },
            );
            results.push(WriteResult::Accepted {
                seq: account.counter,
            });
        }
        device.last_batch = Some(LastBatch {
            id: batch.id,
            digest,
            results: results.clone(),
        });
        Ok(results)
    }
}

fn json<T: Serialize>(
    generation: Generation,
    key_epoch: u32,
    value: T,
) -> Result<Vec<u8>, Refusal> {
    serde_json::to_vec(&Answer {
        generation,
        key_epoch,
        value,
    })
    .map_err(|_| Refusal::Unavailable)
}

impl Transport for MemoryServer {
    fn send(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, CallError> {
        Ok(self.answer(token, call)?)
    }
}
