//! A server in memory, with the same rules as the real one.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};

use bellhop_protocol::accept::{Account as Usage, Admission, Quota, Stored, admit, check, decide};
use bellhop_protocol::ids::{
    AccountId, Bytes, CollectionId, DeviceId, Generation, RecordId, SlotId, Token, TokenHash,
};
use bellhop_protocol::wire::{
    AddDevice, Answer, Bundle, Call, Changes, DeviceState, FinishPairing, LastBatch, Limits,
    NewAccount, NewDevice, RaiseEpoch, Refusal, Row, Slot, SlotState, Version, WriteBatch,
    WriteResult,
};
use serde::Serialize;

use crate::transport::{CallError, Transport};

#[derive(Clone, Debug, Default)]
struct Account {
    usage: Usage,
    rows: BTreeMap<(CollectionId, RecordId), Row>,
}

#[derive(Clone, Debug)]
struct Device {
    id: DeviceId,
    account: AccountId,
    last_batch: Option<LastBatch>,
    bundle: Bundle,
}

#[derive(Clone, Debug)]
struct Pairing {
    account: AccountId,
    ends: u64,
    state: SlotState,
    device: Option<NewDevice>,
}

/// Everything that the server stores, for a restore to an earlier point.
#[derive(Clone, Debug)]
pub struct Database {
    generation: Generation,
    accounts: BTreeMap<AccountId, Account>,
    devices: HashMap<TokenHash, Device>,
    pairings: HashMap<SlotId, Pairing>,
    invites: HashSet<String>,
}

/// What the server allows.
#[derive(Clone, Copy, Debug)]
pub struct MemoryLimits {
    pub request: Limits,
    pub quota: Quota,
    pub page_rows: usize,
    pub account_devices: usize,
    pub pairing_seconds: u64,
}

impl Default for MemoryLimits {
    fn default() -> Self {
        Self {
            request: Limits {
                batch_writes: 100,
                batch_bytes: 4 << 20,
                record_bytes: 1 << 20,
            },
            quota: Quota {
                records: 100_000,
                bytes: 1 << 30,
            },
            page_rows: 100,
            account_devices: 20,
            pairing_seconds: 300,
        }
    }
}

#[derive(Debug)]
pub struct MemoryServer {
    database: Mutex<Database>,
    /// The removed devices, which a restore does not bring back.
    removed: Mutex<HashSet<TokenHash>>,
    clock: Mutex<u64>,
    limits: MemoryLimits,
}

impl Default for MemoryServer {
    fn default() -> Self {
        Self::new(MemoryLimits::default())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl MemoryServer {
    #[must_use]
    pub fn new(limits: MemoryLimits) -> Self {
        Self {
            database: Mutex::new(Database {
                generation: Generation::random(),
                accounts: BTreeMap::new(),
                devices: HashMap::new(),
                pairings: HashMap::new(),
                invites: HashSet::new(),
            }),
            removed: Mutex::default(),
            clock: Mutex::default(),
            limits,
        }
    }

    /// A code that makes one account.
    #[must_use]
    pub fn invite(&self) -> String {
        let code = SlotId::random().to_text();
        lock(&self.database).invites.insert(code.clone());
        code
    }

    pub fn advance_clock(&self, seconds: u64) {
        *lock(&self.clock) += seconds;
    }

    #[must_use]
    pub fn backup(&self) -> Database {
        lock(&self.database).clone()
    }

    /// Goes back to a backup, as `bellhop-server restored` finishes it.
    pub fn restore(&self, backup: Database) {
        let removed = lock(&self.removed);
        let mut database = Database {
            generation: Generation::random(),
            ..backup
        };
        database.devices.retain(|token, _| !removed.contains(token));
        *lock(&self.database) = database;
    }

    /// Goes back to a backup without the command that has to follow.
    pub fn restore_and_forget_the_command(&self, backup: Database) {
        *lock(&self.database) = backup;
    }

    /// Every row of an account.
    #[must_use]
    pub fn rows(&self, account: AccountId) -> Vec<Row> {
        let database = lock(&self.database);
        database
            .accounts
            .get(&account)
            .map(|account| account.rows.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Lets a test play a hostile server.
    pub fn tamper(&self, account: AccountId, change: impl FnOnce(&mut Vec<Row>)) {
        let mut database = lock(&self.database);
        let Some(account) = database.accounts.get_mut(&account) else {
            return;
        };
        let mut rows: Vec<Row> = std::mem::take(&mut account.rows).into_values().collect();
        change(&mut rows);
        account.usage.counter = rows
            .iter()
            .map(|row| row.seq)
            .fold(account.usage.counter, u64::max);
        account.rows = rows
            .into_iter()
            .map(|row| ((row.collection, row.record), row))
            .collect();
    }

    /// Whether these bytes are anywhere in the database.
    #[must_use]
    pub fn holds(&self, bytes: &[u8]) -> bool {
        let database = lock(&self.database);
        let in_rows = database
            .accounts
            .values()
            .flat_map(|account| account.rows.values())
            .any(|row| row.ciphertext.0 == bytes);
        // The base64 of the JSON would hide the bytes in the other parts.
        let text = serde_json::to_string(&Bytes(bytes.to_vec())).unwrap_or_default();
        let batches: Vec<_> = database
            .devices
            .values()
            .map(|device| &device.last_batch)
            .collect();
        in_rows
            || serde_json::to_string(&batches).is_ok_and(|all| all.contains(text.trim_matches('"')))
    }

    fn answer(&self, token: Option<&Token>, call: &Call) -> Result<Vec<u8>, Refusal> {
        let mut database = lock(&self.database);
        let now = *lock(&self.clock);
        let generation = database.generation;
        database.pairings.retain(|_, pairing| pairing.ends > now);
        let open = |value| json(generation, 0, value);
        match call {
            Call::CreateAccount(new) => return self.create(&mut database, new).and_then(open),
            Call::ReadPairing(slot) => {
                let pairing = database.pairings.get(slot).ok_or(Refusal::PairingClosed)?;
                return json(generation, 0, &pairing.state);
            }
            Call::JoinPairing(slot, message) => {
                let pairing = database.pairings.get_mut(slot);
                let state = &mut pairing.ok_or(Refusal::PairingClosed)?.state;
                put(&mut state.join, message)?;
                return open(());
            }
            _ => {}
        }

        let hash = token.ok_or(Refusal::Unauthorized)?.hash();
        let Database {
            accounts,
            devices,
            pairings,
            ..
        } = &mut *database;
        let device = devices.get_mut(&hash).ok_or(Refusal::Unauthorized)?;
        let (id, account_id) = (device.id, device.account);
        let account = accounts.get_mut(&account_id).ok_or(Refusal::Unauthorized)?;
        let epoch = account.usage.key_epoch;
        let mine = |slot: &SlotId, pairings: &HashMap<SlotId, Pairing>| match pairings.get(slot) {
            Some(pairing) if pairing.account == account_id => Ok(pairing.clone()),
            _ => Err(Refusal::PairingClosed),
        };
        match call {
            Call::DeviceState => json(
                generation,
                epoch,
                DeviceState {
                    device: id,
                    last_batch: device.last_batch.clone(),
                    limits: self.limits.request,
                    bundle: device.bundle.clone(),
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
                let changes = Changes {
                    next: rows.last().map_or(*after, |row| row.seq),
                    rows,
                    more,
                    head: account.usage.counter,
                };
                json(generation, epoch, changes)
            }
            Call::Write(batch) => {
                let results = self.write(generation, account, device, batch)?;
                json(generation, epoch, results)
            }
            Call::Devices => {
                let all = devices
                    .values()
                    .filter(|device| device.account == account_id);
                let mut ids: Vec<_> = all.map(|device| device.id).collect();
                ids.sort();
                json(generation, epoch, ids)
            }
            Call::AddDevice(add) => {
                self.add(devices, account_id, epoch, id, add)?;
                json(generation, epoch, ())
            }
            Call::RaiseEpoch(raise) => {
                self.raise(devices, account_id, &mut account.usage, id, raise)?;
                json(generation, raise.to, ())
            }
            Call::DeleteAccount => {
                accounts.remove(&account_id);
                devices.retain(|_, device| device.account != account_id);
                pairings.retain(|_, pairing| pairing.account != account_id);
                json(generation, epoch, ())
            }
            Call::OpenPairing => {
                let slot = Slot {
                    id: SlotId::random(),
                    seconds: self.limits.pairing_seconds,
                };
                pairings.insert(
                    slot.id,
                    Pairing {
                        account: account_id,
                        ends: now + slot.seconds,
                        state: SlotState::default(),
                        device: None,
                    },
                );
                json(generation, epoch, slot)
            }
            Call::AnswerPairing(slot, message) => {
                let mut pairing = mine(slot, pairings)?;
                let result = if pairing.state.join.is_some() {
                    put(&mut pairing.state.answer, message)
                } else {
                    Err(Refusal::PairingClosed)
                };
                pairings.insert(*slot, pairing);
                result?;
                json(generation, epoch, ())
            }
            Call::FinishPairing(slot, FinishPairing { add, message }) => {
                let mut pairing = mine(slot, pairings)?;
                let other = |device: &NewDevice| device.id != add.device.id;
                let result = if pairing.state.answer.is_none()
                    || pairing.device.as_ref().is_some_and(other)
                {
                    Err(Refusal::PairingClosed)
                } else {
                    self.add(devices, account_id, epoch, id, add)
                };
                if result.is_ok() {
                    pairing.device = Some(add.device.clone());
                    pairing.state.finish = Some(message.clone());
                }
                pairings.insert(*slot, pairing);
                result?;
                json(generation, epoch, ())
            }
            Call::CreateAccount(_) | Call::ReadPairing(_) | Call::JoinPairing(..) => {
                Err(Refusal::BadRequest)
            }
        }
    }

    fn create(&self, database: &mut Database, new: &NewAccount) -> Result<(), Refusal> {
        let first = new.devices.first().ok_or(Refusal::BadRequest)?;
        if database.accounts.contains_key(&new.account) {
            let known = database.devices.get(&first.token);
            return if known.is_some_and(|device| device.account == new.account) {
                Ok(())
            } else {
                Err(Refusal::BadInvite)
            };
        }
        if !database.invites.contains(&new.invite) {
            return Err(Refusal::BadInvite);
        }
        for device in &new.devices {
            let add = AddDevice {
                device: device.clone(),
                key_epoch: 1,
            };
            self.add(&mut database.devices, new.account, 1, first.id, &add)?;
        }
        database.invites.remove(&new.invite);
        let mut account = Account::default();
        account.usage.key_epoch = 1;
        database.accounts.insert(new.account, account);
        Ok(())
    }

    fn add(
        &self,
        devices: &mut HashMap<TokenHash, Device>,
        account: AccountId,
        epoch: u32,
        from: DeviceId,
        add: &AddDevice,
    ) -> Result<(), Refusal> {
        let new = &add.device;
        if let Some(known) = devices.get(&new.token) {
            return if known.account == account && known.id == new.id {
                Ok(())
            } else {
                Err(Refusal::BadRequest)
            };
        }
        if add.key_epoch != epoch {
            return Err(Refusal::EpochChanged);
        }
        if new.bundle.0.len() > self.limits.request.record_bytes {
            return Err(Refusal::TooLarge);
        }
        let mut of_account = devices.values().filter(|device| device.account == account);
        if of_account.any(|device| device.id == new.id) {
            return Err(Refusal::BadRequest);
        }
        let count = devices.values().filter(|d| d.account == account).count();
        if count >= self.limits.account_devices {
            return Err(Refusal::TooManyDevices);
        }
        devices.insert(
            new.token,
            Device {
                id: new.id,
                account,
                last_batch: None,
                bundle: Bundle {
                    key_epoch: epoch,
                    from,
                    sealed: new.bundle.clone(),
                },
            },
        );
        Ok(())
    }

    fn raise(
        &self,
        devices: &mut HashMap<TokenHash, Device>,
        account: AccountId,
        usage: &mut Usage,
        from: DeviceId,
        raise: &RaiseEpoch,
    ) -> Result<(), Refusal> {
        if raise.to <= raise.from || raise.remove.contains(&from) {
            return Err(Refusal::BadRequest);
        }
        if raise.from != usage.key_epoch {
            return Err(Refusal::EpochChanged);
        }
        let stays =
            |device: &&mut Device| device.account == account && !raise.remove.contains(&device.id);
        let staying: HashSet<_> = devices.values_mut().filter(stays).map(|d| d.id).collect();
        let named: HashSet<_> = raise.bundles.iter().map(|(id, _)| *id).collect();
        if staying != named || named.len() != raise.bundles.len() {
            return Err(Refusal::DevicesChanged);
        }
        devices.retain(|token, device| {
            let gone = device.account == account && raise.remove.contains(&device.id);
            if gone {
                lock(&self.removed).insert(*token);
            }
            !gone
        });
        for (id, sealed) in &raise.bundles {
            let of_account = |device: &&mut Device| device.account == account && device.id == *id;
            if let Some(device) = devices.values_mut().find(of_account) {
                device.bundle = Bundle {
                    key_epoch: raise.to,
                    from,
                    sealed: sealed.clone(),
                };
            }
        }
        usage.key_epoch = raise.to;
        Ok(())
    }

    fn write(
        &self,
        generation: Generation,
        account: &mut Account,
        device: &mut Device,
        batch: &WriteBatch,
    ) -> Result<Vec<WriteResult>, Refusal> {
        check(batch, &self.limits.request)?;
        let digest = batch.digest();
        if let Admission::Repeated(results) = admit(device.last_batch.as_ref(), batch, &digest)? {
            return Ok(results);
        }
        if batch.generation != generation {
            return Err(Refusal::GenerationChanged);
        }
        let stored = account
            .rows
            .iter()
            .map(|(key, row)| {
                let version = Version {
                    seq: row.seq,
                    write_id: row.write_id,
                };
                let bytes = row.ciphertext.0.len() as u64;
                (*key, Stored { version, bytes })
            })
            .collect();
        let results = decide(
            &mut account.usage,
            &self.limits.quota,
            &stored,
            &batch.writes,
        );
        for (write, result) in batch.writes.iter().zip(&results) {
            let WriteResult::Accepted { seq } = *result else {
                continue;
            };
            let row = Row {
                collection: write.collection,
                record: write.record,
                seq,
                write_id: write.write_id,
                key_epoch: write.key_epoch,
                deleted: write.deleted,
                ciphertext: write.ciphertext.clone(),
                generation,
            };
            account.rows.insert((row.collection, row.record), row);
        }
        device.last_batch = Some(LastBatch {
            id: batch.id,
            digest,
            results: results.clone(),
        });
        Ok(results)
    }
}

/// Fills a message of a pairing once. The same message again is a retry.
fn put(place: &mut Option<Bytes>, message: &Bytes) -> Result<(), Refusal> {
    match place {
        Some(there) if there != message => Err(Refusal::PairingClosed),
        _ => {
            *place = Some(message.clone());
            Ok(())
        }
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
